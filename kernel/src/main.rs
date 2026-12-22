//! gen kernel: entry point.
//!
//! See `docs/concepts.md` for the design and `docs/status.md` for what
//! works where.

#![no_std]
#![no_main]

extern crate alloc;

mod a2ui;
mod anticipate;
mod a2ui_process;
mod a2ui_schema;
mod adb_proto;
#[cfg(feature = "board-pixel8")]
mod lastlog;
mod appfunctions;
mod blk;
#[cfg(feature = "board-pixel8")]
mod bigcore;
mod camera;
mod board;
mod cell;
mod cells_builtin;
#[cfg(feature = "conformance")]
mod conformance;
mod console;
mod contract;
mod debug_bridge;
mod device_functions;
mod drbg;
mod entropy;
mod exceptions;
mod fdt;
mod fdt_read;
mod font;
mod font8x8;
mod framebuffer;
mod function;
mod generator;
mod gfx;
mod guest;
mod gic;
mod gpu;
#[cfg(feature = "board-pixel8")]
mod dwc3;
#[cfg(feature = "board-pixel8")]
mod goodix;
#[cfg_attr(not(feature = "board-pixel8"), allow(dead_code))]
mod goodix_proto;
mod heap;
mod https;
mod hyp;
mod input;
mod irq;
#[allow(dead_code)] // the hardware model in it is used only by the proofs
mod isolation;
mod mmu;
mod overlay;
mod permission;
mod photo;
mod png;
mod model;
mod net;
mod nic;
mod provider;
mod registry;
mod registry_net;
mod keyboard;
mod local_model;
mod rtc;
mod wifi;
#[cfg(feature = "board-pixel8")]
mod s2mpg14_rtc;
use gen_https::date;
mod screen_log;
mod shell;
mod signals;
mod sketch;
mod smp;
#[allow(dead_code)] // the hardware model in it is used only by the proofs
mod stage2;
mod store;
mod timer;
mod uart;
mod vconsole;
mod vgpu;
mod vblk;
mod vdev;
mod vpci;
mod vqueue;
mod vgic;
mod virtio;
mod vm;
#[cfg(feature = "board-pixel8")]
mod ufs;
#[cfg(feature = "board-pixel8")]
mod zuma;
#[cfg(feature = "board-pixel8")]
mod zuma_i2c;
#[cfg(feature = "board-pixel8")]
mod zuma_camera;
#[cfg(feature = "board-pixel8")]
mod camera_tables;
#[cfg(feature = "board-pixel8")]
mod develop;
#[cfg(feature = "board-pixel8")]
mod zuma_csis;
#[cfg(feature = "board-pixel8")]
#[allow(dead_code)] // the hardware model in it is used only by the proofs
mod s2mpu;
#[cfg(feature = "board-pixel8")]
mod zuma_s2mpu;
#[cfg(feature = "board-pixel8")]
mod zuma_pcie;
#[cfg(feature = "board-pixel8")]
mod wifi_proto;
#[cfg(feature = "board-pixel8")]
mod zuma_wifi;

use core::arch::{asm, global_asm};
use core::panic::PanicInfo;

// Entry point. QEMU starts every core here; only core 0 continues.
global_asm!(
    r#"
.section .text.boot
.global _start
_start:
    // The arm64 Linux Image header (Linux: Documentation/arch/arm64/
    // booting.rst), so a phone's bootloader accepts the raw image
    // (tools/image.py) as a kernel. QEMU loads the ELF and starts here too.
    b       relocate                // code0
    .long   0                       // code1
    .quad   0                       // text_offset
    .quad   __image_size            // memory the kernel needs from _start
    .quad   0b1010                  // little endian, 4 KiB pages, anywhere
    .quad   0, 0, 0
    .ascii  "ARM\x64"              // magic
    .long   0

    // A bootloader may load the image anywhere (2 MiB aligned). Until it
    // runs where it was linked, this code uses only PC-relative addresses:
    // copy the image there, then jump to the copy. The MMU is off, so data
    // goes straight to memory; only the instruction cache can hold stale
    // lines. x19 keeps the device tree the bootloader passed in x0 (0 if
    // none) for kmain, x20 where the image was loaded (a guest bundle may
    // follow it: guest::appended_bundle).
relocate:
    mov     x19, x0
    adr     x20, _start             // where the bootloader put us, for kmain
    adr     x1, _start              // where we run
    ldr     x2, =_start             // where we were linked
    cmp     x1, x2
    b.eq    6f
    ldr     x3, =__image_end
    sub     x4, x3, x2              // bytes to copy, a multiple of 8
    cmp     x2, x1
    b.hi    8f
    // Copying down, front to back, would overwrite this loop while it
    // runs. So copy the first 4 KiB (this code) alone, continue in the
    // copy, and copy the rest from there; the 2 MiB alignment keeps the
    // two first pages apart.
    mov     x6, #0x1000
    sub     x4, x4, x6
11: ldr     x5, [x1], #8
    str     x5, [x2], #8
    subs    x6, x6, #8
    b.ne    11b
    dsb     sy
    ic      iallu
    dsb     sy
    isb
    ldr     x5, =7f
    br      x5
7:  ldr     x5, [x1], #8            // the rest, front to back
    str     x5, [x2], #8
    subs    x4, x4, #8
    b.ne    7b
    b       9f
8:  add     x1, x1, x4              // copying up: back to front, which
    add     x2, x2, x4              // never reaches this code
10: ldr     x5, [x1, #-8]!
    str     x5, [x2, #-8]!
    subs    x4, x4, #8
    b.ne    10b
9:  dsb     sy
    ic      iallu
    dsb     sy
    isb
    ldr     x1, =6f
    br      x1
6:  mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbz     x1, 2f
1:  wfe
    b       1b
2:  mrs     x1, CurrentEL           // started at EL2: set up the hypervisor
    cmp     x1, #(2 << 2)           // (hyp.rs), then continue at EL1
    b.ne    5f
    ldr     x3, =__hyp_stack_top
    bl      hyp_boot
    adr     x1, 5f
    msr     elr_el2, x1
    mov     x1, #0x3c5              // EL1h, interrupts masked
    msr     spsr_el2, x1
    eret
5:  mov     x1, #(1 << 20)      // CPACR_EL1.FPEN = 0b01: FP/SIMD for the kernel only,
    msr     cpacr_el1, x1       // must equal isolation::CPACR_EL1 (checked in kmain)
    isb
    ldr     x1, =__stack_top
    mov     sp, x1
    ldr     x1, =__bss_start
    ldr     x2, =__bss_end
3:  cmp     x1, x2
    b.hs    4f
    str     xzr, [x1], #8
    b       3b
4:  mov     x0, x19
    mov     x1, x20
    bl      kmain
    b       1b
"#
);

#[unsafe(no_mangle)]
extern "C" fn kmain(device_tree: usize, loaded_at: usize) -> ! {
    // On the core gen moved to (bigcore.rs), the bootloader's arguments.
    #[cfg(feature = "board-pixel8")]
    let (device_tree, loaded_at, moved) = bigcore::arrived(device_tree, loaded_at);
    debug_bridge::mark("kmain");
    println!("gen: hello from the kernel");
    #[cfg(feature = "board-pixel8")]
    if moved {
        println!("gen: started again on core {:#x}", bigcore::affinity(bigcore::mpidr()));
    }
    println!("gen: running at EL{} on {}", current_el(), board::NAME);
    debug_bridge::early_smc_probe();
    // Without a device tree (QEMU booting gen's ELF) gen does not know
    // what RAM there is, so it uses only the memory it always needs.
    let (guest_gibs, initrd, args, _fast_cpu) =
        if device_tree != 0 { check_memory(device_tree) } else { (0, None, fdt_read::Args::new(), None) };
    if !args.as_str().is_empty() {
        println!("gen: boot arguments: {}", args.as_str());
    }
    guest::set_args(args);
    // gen runs on one core: the fastest one (Pixel 8: the Cortex-X3).
    #[cfg(feature = "board-pixel8")]
    bigcore::move_to(_fast_cpu, device_tree, loaded_at);
    // Why the last boot stopped, if it panicked (Pixel 8, warm reset).
    #[cfg(feature = "board-pixel8")]
    // SAFETY: the MMU is off and nothing has used guest RAM yet.
    unsafe {
        lastlog::print_saved()
    };
    // `gen.reset_to=fastboot`: any later reset (a hang caught by the
    // watchdog included) should stop in Fastboot, for unattended testing.
    #[cfg(feature = "board-pixel8")]
    if guest::args().get("reset_to") == Some("fastboot") {
        debug_bridge::arm_fastboot_on_reset();
    }
    // With gen.bringup=1, show progress on screen until the shell draws
    // (the screen log works before the MMU is on).
    screen_log::progress("gen is starting");

    exceptions::init();
    mmu::init(guest_gibs);
    debug_bridge::mark("the MMU");
    // A guest bundle may come after gen's own image (a phone's boot image:
    // the Pixel 8's bootloader passes only the board's ramdisks under
    // `fastboot boot`) or as the initial RAM disk (QEMU); copy it into guest
    // RAM before anything else uses that.
    if hyp::available() {
        let appended = guest::appended_bundle(loaded_at as u64);
        let places = [appended.map(|r| ("after gen's image", r)), initrd.map(|r| ("in the initial RAM disk", r))];
        for (what, range) in places.into_iter().flatten() {
            println!("gen: looking for a guest bundle {what} at {:#x}..{:#x}", range.start, range.end());
            let found = mmu::with_mapped_read_only(range.start, range.end(), || {
                // SAFETY: the range is mapped for the call; check_memory
                // checked guest RAM is free RAM, which mmu::init mapped.
                unsafe { guest::load_from_initrd(range, guest_gibs) }
            });
            match found {
                Ok(Some(l)) => {
                    println!("gen: guest bundle at {:#x}, {} bytes, copied to {:#x}", l.from, l.len, l.to);
                    break;
                }
                Ok(None) => println!("gen: no guest bundle there"),
                Err(e) => println!("gen: cannot load the guest bundle: {e}"),
            }
        }
    }
    println!(
        "gen: MMU on, user window {:#x} ({} KiB)",
        mmu::USER_WINDOW,
        mmu::USER_WINDOW_SIZE / 1024
    );
    for va in [board::GIC.distributor as u64, cells_builtin::KERNEL_IMAGE, mmu::USER_WINDOW, isolation::GUEST_RAM_END] {
        match mmu::translate(va) {
            Some(pa) => println!("gen:   {va:#011x} -> {pa:#011x}"),
            None => println!("gen:   {va:#011x} -> unmapped"),
        }
    }
    // SAFETY: a breakpoint traps into our handler, which skips it.
    unsafe { asm!("brk #42") };

    gic::init();
    println!("gen: interrupt controller GICv{}", gic::version());
    debug_bridge::mark("the GIC");
    timer::init();
    irq::enable();
    while timer::ticks() < 3 {
        // SAFETY: sleeps until the next interrupt.
        unsafe { asm!("wfi") };
    }
    debug_bridge::mark("the timer and interrupts");
    println!(
        "gen: timer ticked {} times at {} Hz (timer: {})",
        timer::ticks(),
        timer::TICK_HZ,
        match board::TIMER {
            board::Timer::Physical { .. } => "physical",
            board::Timer::Virtual { .. } => "virtual",
        }
    );
    exceptions::fp_self_test();
    let mut functions = alloc::vec::Vec::new();
    functions.push(alloc::string::String::from("clock#now"));
    println!(
        "gen: heap works: {:?} ({} bytes used)",
        functions,
        heap::used()
    );
    println!("gen: running Cell 'hello'");
    println!("gen: -> {}", cell::run(cells_builtin::hello(), &[]));
    debug_bridge::mark("a Cell at EL0");
    isolation_self_test();
    // A guest has the virtual timer, so gen must tick with the physical one.
    let tick_physical = matches!(board::TIMER, board::Timer::Physical { .. });
    if hyp::available() && !tick_physical {
        println!("gen: hypervisor at EL2 not used: gen ticks with the virtual timer, which a guest needs");
    }
    if hyp::available() && tick_physical {
        hyp::init();
    debug_bridge::mark("hyp::init");
        println!("gen: hypervisor at EL2, guest RAM {:#x}..{:#x}", isolation::GUEST_RAM_START, isolation::GUEST_RAM_END);
        if mmu::guest_gibs() > 0 {
            println!(
                "gen: and {} GiB more at {:#x}",
                mmu::guest_gibs(),
                isolation::GUEST_HIGH_START
            );
        }
        vm::self_test();
    debug_bridge::mark("the guest self test");
        // The other cores, as workers (smp.rs).
        if smp::start_workers() > 0 {
            smp::self_test();
        }
        debug_bridge::mark("workers");
        gic::enable(vm::TIMER_IRQ);
        gic::enable(gic::KICK);
        // `gen.guest=off`: everything but the guest (for bisecting).
        if guest::args().get("guest") != Some("off") {
            boot_guest();
        } else {
            println!("gen: gen.guest=off, not booting the guest");
        }
    debug_bridge::mark("boot_guest");
    }

    device_functions::register_all(function::registry());
    provider::attach(function::registry());
    camera::init(function::registry());
    signals::register(function::registry());
    #[cfg(feature = "conformance")]
    https::register(function::registry());
    debug_bridge::mark("providers attached (the guest's hello, if any)");
    for f in function::registry().iter() {
        println!(
            "gen: function {} ({} params, returns {:?}): {}",
            f.id,
            f.params.len(),
            f.returns,
            f.instructions
        );
    }
    println!("gen: running Cell 'clock' with grants [clock#now, weather#today]");
    println!(
        "gen: -> {}",
        cell::run(cells_builtin::clock(), &["clock#now", "weather#today"])
    );

    #[cfg(feature = "conformance")]
    conformance::boot();

    debug_bridge::init();
    // On the phone the frame source comes over the bridge.
    camera::attach_bridge(function::registry());
    https::register(function::registry());
    #[cfg(feature = "test-wifi")]
    wifi::attach(alloc::boxed::Box::new(wifi::test::Pretend));
    #[cfg(feature = "board-pixel8")]
    for camera in [
        camera::Builtin {
            id: "main",
            name: "Main camera",
            facing: "back",
            ready: zuma_csis::ready_main,
            shoot: zuma_csis::shoot_main,
        },
        camera::Builtin {
            id: "front",
            name: "Front camera",
            facing: "front",
            ready: zuma_csis::ready_front,
            shoot: zuma_csis::shoot_front,
        },
        camera::Builtin {
            id: "wide",
            name: "Ultra wide camera",
            facing: "back",
            ready: zuma_csis::ready_wide,
            shoot: zuma_csis::shoot_wide,
        },
    ] {
        camera::add_builtin(function::registry(), camera);
    }
    debug_bridge::mark("the debug bridge (USB)");
    screen_log::progress("gen is starting");
    let gpu = gpu::Gpu::init(generator::SCREEN_WIDTH, generator::SCREEN_HEIGHT);
    let input = gpu.as_ref().and_then(|g| input::Input::init(g.width, g.height));
    debug_bridge::mark("the display and touch");
    #[cfg(feature = "board-pixel8")]
    {
        // Touch and USB work now: go straight to the home screen (the log
        // stays readable with `adb shell dmesg`). Only a failed touch
        // bring-up keeps the log on screen, since then there is no other
        // way to read it.
        zuma::log_usb_state();
        if !matches!(input, Some(input::Input::Goodix { .. })) {
            println!("touch: not started (see the lines above)");
            zuma::hold_log(120);
        }
    }
    println!(
        "gen: display {}, touch {}",
        if gpu.is_some() { "ready" } else { "missing" },
        if input.is_some() { "ready" } else { "missing" }
    );
    let mut store = store::Store::open();
    let mut surface = None;
    let mut history = alloc::vec::Vec::new();
    match store.as_mut().map(|s| (s.capacity(), s.load(function::registry()))) {
        None => println!("gen: no disk; nothing will survive a reboot"),
        Some((bytes, Ok(None))) => println!("gen: store: empty disk ({} KiB)", bytes / 1024),
        Some((_, Ok(Some(saved)))) => {
            println!("gen: store: loaded {} generated Cells", saved.cells);
            surface = saved.surface;
            history = saved.history;
        }
        Some((_, Err(e))) => println!("gen: store: unreadable, starting empty: {e}"),
    }
    if function::registry().iter().all(|f| !matches!(f.implementation, function::Implementation::Cell { .. })) {
        println!("gen: nothing is installed; everything will be generated on demand");
    }
    // The model: on its own virtio-console (QEMU), else over the debug
    // bridge once a host opens the model stream (docs/debug-bridge.md).
    let model_link: Option<alloc::boxed::Box<dyn model::LineLink>> = match console::Console::init() {
        Some(c) => {
            println!("gen: model backend: host bridge");
            Some(alloc::boxed::Box::new(c))
        }
        None => debug_bridge::model_link().map(|l| {
            println!("gen: model backend: through the debug bridge, when a host connects");
            alloc::boxed::Box::new(l) as alloc::boxed::Box<dyn model::LineLink>
        }),
    };
    // A model on the device, if one was put in the RAM a guest would have.
    let local = if guest::present() || guest::args().get("model") == Some("host") {
        None
    } else {
        // SAFETY: no guest was booted, and none is later.
        unsafe { local_model::find(mmu::guest_gibs()) }
    };
    let local = local.and_then(|found| {
        found.map_err(|e| println!("gen: model: cannot use the one on this device: {e}")).ok()
    });
    let link = model_link.map(model::HostLink::over);
    let backend: Option<alloc::boxed::Box<dyn model::ModelBackend>> = match (local, &link) {
        (Some(session), link) => {
            println!("gen: model backend: on this device");
            let host = link.clone().map(|l| alloc::boxed::Box::new(model::HostBridge(l)) as _);
            let mut local = local_model::Local::new(session, host);
            local.warm(&generator::function_list());
            Some(alloc::boxed::Box::new(local))
        }
        (None, Some(link)) => Some(alloc::boxed::Box::new(model::HostBridge(link.clone()))),
        (None, None) => None,
    };
    let toolchain: alloc::boxed::Box<dyn model::Toolchain> = match link {
        Some(link) => alloc::boxed::Box::new(model::HostToolchain(link)),
        None => alloc::boxed::Box::new(model::NoToolchain),
    };
    let generator = backend.map(|backend| {
        let mut generator = generator::Generator::new(backend, toolchain);
        if !history.is_empty() {
            println!("gen: store: the model remembers {} messages", history.len());
            generator.restore(core::mem::take(&mut history));
        }
        generator
    });
    if let Some(gpu) = gpu {
        shell::run(gpu, input, generator, store, surface);
    }

    loop {
        guest::idle();
        debug_bridge::service();
    }
}

/// Boot the guest in the bundle QEMU loaded, if any. It becomes the
/// external provider (docs/hypervisor.md, M3): `provider::attach` talks to
/// it, and it runs whenever gen waits for it or is idle.
fn boot_guest() {
    let bundle = match guest::find() {
        Ok(Some(b)) => b,
        Ok(None) => return,
        Err(e) => {
            println!("gen: {e}");
            return;
        }
    };
    println!("gen: booting the guest bundle: {}", bundle.cmdline);
    match guest::boot(&bundle) {
        Ok(vm) => guest::offer(vm),
        Err(e) => println!("gen: cannot boot the guest: {e}"),
    }
}


/// Check, against the device tree the bootloader passed, that the memory
/// gen is about to use is RAM and holds nothing reserved (firmware, the
/// display's buffer, TrustZone). On a phone, writing there can hang or
/// reset the device, so a mismatch stops the boot with a clear message.
///
/// Returns how many GiBs of high guest RAM (`isolation::GUEST_HIGH_START`)
/// the board has free for the hypervisor: whole GiBs of RAM with nothing
/// reserved, counted from the first, up to `GUEST_HIGH_GIBS_MAX`; and where
/// the initial RAM disk is, if the bootloader loaded one; and gen's boot
/// arguments.
fn check_memory(device_tree: usize) -> (u64, Option<fdt_read::Range>, fdt_read::Args, Option<u64>) {
    use fdt_read::{CheckError, Range};
    // SAFETY: the bootloader passes a device tree here; its header is read
    // first and only `total_size` bytes after it.
    let blob = unsafe {
        let Some(size) = fdt_read::total_size(device_tree) else {
            panic!("no device tree at {device_tree:#x} (bad magic)");
        };
        core::slice::from_raw_parts(device_tree as *const u8, size)
    };
    let memory = fdt_read::memory(blob).unwrap_or_else(|e| panic!("device tree at {device_tree:#x}: {e}"));
    let mut regions = alloc::vec![("kernel", Range { start: isolation::RAM_START, size: isolation::RAM_SIZE })];
    if hyp::available() {
        regions.push(("guest", Range { start: isolation::GUEST_RAM_START, size: isolation::GUEST_RAM_SIZE }));
    }
    for (name, region) in regions {
        match fdt_read::check(&memory, region) {
            Ok(()) => {}
            Err(CheckError::NotRam) => panic!(
                "{name} memory {:#x}..{:#x} is not RAM according to the device tree",
                region.start,
                region.end()
            ),
            Err(CheckError::Reserved(r)) => panic!(
                "{name} memory {:#x}..{:#x} overlaps reserved {:#x}..{:#x}",
                region.start,
                region.end(),
                r.start,
                r.end()
            ),
        }
    }
    println!(
        "gen: device tree at {device_tree:#x}: {} RAM ranges, {} reserved; gen's memory is free",
        memory.ram.len,
        memory.reserved.len
    );
    let mut gibs = 0;
    while hyp::available() && gibs < isolation::GUEST_HIGH_GIBS_MAX {
        let gib = Range { start: isolation::GUEST_HIGH_START + gibs * isolation::BLOCK_1G, size: isolation::BLOCK_1G };
        if fdt_read::check(&memory, gib).is_err() {
            break;
        }
        gibs += 1;
    }
    smp::set_cpus(memory.cpus);
    (gibs, memory.initrd, memory.args, memory.fast_cpu)
}

/// Run Cells that break the rules and check that each one is stopped the
/// way docs/verification.md says. Kani proves the rules; this checks that
/// the hardware, as configured, enforces them. Any surprise panics, which
/// fails every CI job that boots the kernel.
fn isolation_self_test() {
    use cell::Outcome;
    let cpacr: u64;
    // SAFETY: reading a system register has no side effects.
    unsafe { asm!("mrs {}, cpacr_el1", out(reg) cpacr) };
    assert_eq!(cpacr, isolation::CPACR_EL1, "isolation self-test: CPACR_EL1");

    println!("gen: running Cell 'snoop'");
    let outcome = cell::run(cells_builtin::snoop(), &[]);
    println!("gen: -> {outcome}");
    assert!(
        matches!(outcome, Outcome::Faulted { class: 0x24, far: cells_builtin::KERNEL_IMAGE, .. }),
        "isolation self-test: snoop must fault reading kernel memory"
    );

    println!("gen: running Cell 'fpu' (reads v0)");
    let outcome = cell::run(cells_builtin::fpu(), &[]);
    println!("gen: -> {outcome}");
    assert!(
        matches!(outcome, Outcome::Faulted { class: isolation::EC_FP_ACCESS, .. }),
        "isolation self-test: a Cell must not reach FP/SIMD registers"
    );

    println!("gen: running Cell 'stash' (fills the window), then 'scan' (looks for it)");
    let outcome = cell::run(cells_builtin::stash(), &[]);
    assert!(matches!(outcome, Outcome::Exited(0)), "isolation self-test: stash must run: {outcome}");
    let outcome = cell::run(cells_builtin::scan(), &[]);
    println!("gen: -> {outcome}");
    assert!(
        matches!(outcome, Outcome::Exited(0)),
        "isolation self-test: a Cell must not see what the previous Cell left in the window"
    );

    println!("gen: running Cell 'spin' (never exits) with a 3-tick budget");
    let outcome = cell::run_with_budget(cells_builtin::spin(), &[], 3);
    println!("gen: -> {outcome}");
    assert!(
        matches!(outcome, Outcome::RanTooLong { .. }),
        "isolation self-test: a Cell that never exits must be stopped"
    );
}

/// The exception level we run at (EL1 = kernel, EL0 = user programs).
fn current_el() -> u64 {
    let el: u64;
    // SAFETY: reading CurrentEL has no side effects.
    unsafe { asm!("mrs {}, CurrentEL", out(reg) el) };
    (el >> 2) & 0b11
}

/// Ask QEMU to exit through Arm semihosting (needs `-semihosting`).
fn exit_qemu(code: u64) -> ! {
    const SYS_EXIT: u64 = 0x18;
    const ADP_STOPPED_APPLICATION_EXIT: u64 = 0x20026;
    let block = [ADP_STOPPED_APPLICATION_EXIT, code];
    // SAFETY: `hlt #0xf000` is the AArch64 semihosting call; QEMU handles it.
    unsafe {
        asm!("hlt #0xf000", in("w0") SYS_EXIT, in("x1") block.as_ptr());
    }
    loop {
        // SAFETY: parks the core if semihosting is unavailable.
        unsafe { asm!("wfe") };
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("gen: panic: {info}");
    if board::CAN_EXIT {
        exit_qemu(1)
    }
    // A phone: keep the reason on screen.
    screen_log::show("gen stopped", true);
    // The Pixel 8 keeps the log and restarts into the bootloader, so the
    // host can boot gen again without anyone holding buttons. Only once: a
    // panic on the way there just stops.
    #[cfg(feature = "board-pixel8")]
    {
        use core::sync::atomic::{AtomicBool, Ordering};
        static PANICKED: AtomicBool = AtomicBool::new(false);
        if !PANICKED.swap(true, Ordering::Relaxed) {
            lastlog::save();
            // Long enough to read or photograph: the log is often lost.
            debug_bridge::restart_after_panic(20);
        }
    }
    loop {
        // SAFETY: parks the core.
        unsafe { asm!("wfe") };
    }
}
