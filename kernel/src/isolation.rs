//! The rules that keep a Cell inside its box, as plain functions.
//!
//! Everything here is pure: no registers, no assembly, no global state. The
//! kernel uses these functions to build its page tables (`mmu.rs`) and to
//! check what a Cell hands to a system call (`cell.rs`). Because they are
//! pure, the same source also compiles on the host, where the harnesses at
//! the bottom of this file are model-checked with Kani (see `verify/` and
//! `docs/verification.md`). Kani explores every value of the symbolic
//! inputs, so a passing harness is a proof for all inputs, not a test of a
//! few.
//!
//! The one piece that is a model rather than kernel code is `walk`, which
//! describes how the AArch64 MMU reads these tables (stage 1, 4 KiB granule,
//! 39-bit addresses, starting at level 1). The proofs are about the tables
//! the kernel really builds, as that model of the hardware sees them.

// ---------------------------------------------------------------- memory map

// Where each board puts gen (see kernel/src/board/). gen's RAM and guest
// RAM must fit in one 1 GiB block that holds nothing else, and every
// device gen uses lies in one of `DEVICE_GIBS`, 1 GiB blocks mapped as
// device memory for the kernel only. The proofs below hold for whichever
// board is compiled in; tools/kani_check.py runs them for every board.

/// QEMU `virt`: RAM from 1 GiB, every device below it.
#[cfg(not(any(feature = "board-pixel4", feature = "board-pixel8")))]
pub const RAM_START: u64 = 0x4000_0000;
#[cfg(not(any(feature = "board-pixel4", feature = "board-pixel8")))]
pub const DEVICE_GIBS: [u64; 1] = [0];

/// Pixel 4: peripherals below 1 GiB, the bootloader's framebuffer in the
/// third GiB (with firmware regions, so device memory: never read
/// speculatively), and gen in the fourth, which the device tree must show
/// as free RAM (`fdt_read::check`).
#[cfg(feature = "board-pixel4")]
pub const RAM_START: u64 = 0xc000_0000;
#[cfg(feature = "board-pixel4")]
pub const DEVICE_GIBS: [u64; 2] = [0, 2];

/// Pixel 8: peripherals below 1 GiB, the bootloader's framebuffer at
/// 0xfac0_0000 in the fourth GiB (device memory, as on the Pixel 4), and
/// gen at 36 GiB, in the third of its four 2 GiB RAM banks (0x8000_0000,
/// 0x8_8000_0000, 0x9_0000_0000, 0x9_8000_0000), away from the firmware
/// carve-outs in the first; the device tree check confirms it is free.
#[cfg(feature = "board-pixel8")]
pub const RAM_START: u64 = 0x9_0000_0000;
#[cfg(feature = "board-pixel8")]
pub const DEVICE_GIBS: [u64; 2] = [0, 3];

pub const RAM_SIZE: u64 = 128 * 1024 * 1024; // matches `-m 128M`
pub const BLOCK_2M: u64 = 2 * 1024 * 1024;
pub const BLOCK_1G: u64 = 1024 * 1024 * 1024;
/// The level 1 entry (1 GiB block) that holds gen's RAM.
pub const RAM_GIB: u64 = RAM_START / BLOCK_1G;
const _: () = assert!(RAM_START % BLOCK_1G == 0, "RAM must start on a 1 GiB boundary");

/// Is `va` in one of the device blocks?
pub const fn is_device(va: u64) -> bool {
    let mut i = 0;
    while i < DEVICE_GIBS.len() {
        if va / BLOCK_1G == DEVICE_GIBS[i] {
            return true;
        }
        i += 1;
    }
    false
}
/// Addresses at or above this are outside TTBR0's 39-bit range.
pub const VA_LIMIT: u64 = 1 << 39;

/// RAM above gen's own belongs to a guest of the hypervisor (`stage2.rs`):
/// QEMU runs with `-m 384M` or more when there is one. gen maps it for
/// itself only, to load a guest and read the buffers it hands over, never
/// as executable and never for a Cell. Without the hypervisor nothing there
/// is touched.
pub const GUEST_RAM_START: u64 = RAM_START + RAM_SIZE;
pub const GUEST_RAM_SIZE: u64 = 256 * 1024 * 1024;
pub const GUEST_RAM_END: u64 = GUEST_RAM_START + GUEST_RAM_SIZE;
const _: () = assert!(GUEST_RAM_END <= RAM_START + BLOCK_1G, "gen and guest RAM must share one 1 GiB block");

/// A guest's RAM beyond those 256 MiB (an Android guest needs GiBs): the
/// whole GiBs of RAM right after gen's GiB, as many as the board has, up to
/// `GUEST_HIGH_GIBS_MAX`. gen finds how many at boot (`check_memory` in
/// main.rs reads the device tree) and maps them like guest RAM above:
/// kernel data, never executable, never for a Cell. 1 GiB blocks, so no
/// more tables.
pub const GUEST_HIGH_START: u64 = RAM_START + BLOCK_1G;
pub const GUEST_HIGH_GIBS_MAX: u64 = 4;
pub const GUEST_HIGH_GIB: u64 = GUEST_HIGH_START / BLOCK_1G;
const _: () = assert!(GUEST_HIGH_START + GUEST_HIGH_GIBS_MAX * BLOCK_1G <= VA_LIMIT);
const _: () = {
    let mut k = 0;
    while k < GUEST_HIGH_GIBS_MAX {
        assert!(!is_device((GUEST_HIGH_GIB + k) * BLOCK_1G), "guest RAM GiBs must not be device space");
        k += 1;
    }
};

/// Is `addr` in the first `gibs` GiBs of high guest RAM?
pub const fn in_guest_high(addr: u64, gibs: u64) -> bool {
    addr >= GUEST_HIGH_START && addr - GUEST_HIGH_START < gibs * BLOCK_1G
}

/// The only memory a Cell can touch: the last 2 MiB of RAM.
pub const USER_WINDOW: u64 = RAM_START + RAM_SIZE - BLOCK_2M;
pub const USER_WINDOW_SIZE: u64 = BLOCK_2M;
pub const USER_WINDOW_END: u64 = USER_WINDOW + USER_WINDOW_SIZE;

// Descriptor bits.
pub const VALID_BLOCK: u64 = 0b01;
pub const VALID_TABLE: u64 = 0b11;
pub const ATTR_DEVICE: u64 = 0 << 2; // MAIR index 0
pub const ATTR_NORMAL: u64 = 1 << 2; // MAIR index 1
pub const AP_EL1_ONLY: u64 = 0b00 << 6;
pub const AP_EL0_RW: u64 = 0b01 << 6;
pub const INNER_SHAREABLE: u64 = 0b11 << 8;
pub const ACCESSED: u64 = 1 << 10;
pub const PXN: u64 = 1 << 53; // the kernel may not execute
pub const UXN: u64 = 1 << 54; // a Cell may not execute

/// Level 1 entry for device block `gib`: MMIO, for the kernel only.
pub const fn l1_device_entry(gib: u64) -> u64 {
    (gib * BLOCK_1G) | VALID_BLOCK | ATTR_DEVICE | AP_EL1_ONLY | ACCESSED | PXN | UXN
}

/// Level 1 entry for high guest RAM block `gib`: data for the kernel only.
pub const fn l1_guest_entry(gib: u64) -> u64 {
    (gib * BLOCK_1G) | VALID_BLOCK | ATTR_NORMAL | INNER_SHAREABLE | AP_EL1_ONLY | ACCESSED | PXN | UXN
}

/// Level 1 entry `RAM_GIB`: points at the level 2 table that maps RAM.
pub const fn l1_ram_entry(l2_table_pa: u64) -> u64 {
    l2_table_pa | VALID_TABLE
}

/// EL2's own identity map (`hyp_boot`'s TTBR0_EL2): the board's device
/// GiBs as Device-nGnRE and never executable, gen's RAM GiB as normal
/// memory (the hypervisor's code, stack and the guests' saved contexts live
/// there), nothing else. EL2 never touches high guest RAM, so it is left
/// out: firmware may have reserved parts of those GiBs, and a normal
/// mapping would let the CPU read them speculatively.
pub const fn hyp_l1_table() -> [u64; 512] {
    const AF: u64 = 1 << 10;
    const AP_RES1: u64 = 1 << 6; // AP[1] is RES1 at EL2
    const XN: u64 = 1 << 54;
    let mut table = [0; 512];
    let mut i = 0;
    while i < DEVICE_GIBS.len() {
        let gib = DEVICE_GIBS[i];
        table[gib as usize] = (gib * BLOCK_1G) | VALID_BLOCK | ATTR_DEVICE | AP_RES1 | AF | XN;
        i += 1;
    }
    table[RAM_GIB as usize] = RAM_START | VALID_BLOCK | ATTR_NORMAL | INNER_SHAREABLE | AP_RES1 | AF;
    table
}

/// Level 2 entry `index`: one 2 MiB block of RAM. Only the user window is
/// open to EL0, and the kernel may not execute it; guest RAM is the
/// kernel's data, never executable; the rest is the kernel's and a Cell may
/// not execute it.
pub const fn l2_ram_entry(index: u64) -> u64 {
    let addr = RAM_START + index * BLOCK_2M;
    let normal = VALID_BLOCK | ATTR_NORMAL | INNER_SHAREABLE | ACCESSED;
    if addr == USER_WINDOW {
        addr | normal | AP_EL0_RW | PXN
    } else if addr >= GUEST_RAM_START {
        addr | normal | AP_EL1_ONLY | PXN | UXN
    } else {
        addr | normal | AP_EL1_ONLY | UXN
    }
}

/// Fill both tables the way the kernel uses them. `l2_table_pa` is where the
/// level 2 table lives in physical memory; `guest_gibs` GiBs of high guest
/// RAM are mapped (at most `GUEST_HIGH_GIBS_MAX`).
pub fn build_tables(l1: &mut [u64; 512], l2: &mut [u64; 512], l2_table_pa: u64, guest_gibs: u64) {
    *l1 = [0; 512];
    *l2 = [0; 512];
    let mut d = 0;
    while d < DEVICE_GIBS.len() {
        l1[DEVICE_GIBS[d] as usize] = l1_device_entry(DEVICE_GIBS[d]);
        d += 1;
    }
    l1[RAM_GIB as usize] = l1_ram_entry(l2_table_pa);
    let mut i = 0;
    while i < (RAM_SIZE + GUEST_RAM_SIZE) / BLOCK_2M {
        l2[i as usize] = l2_ram_entry(i);
        i += 1;
    }
    let mut k = 0;
    while k < guest_gibs && k < GUEST_HIGH_GIBS_MAX {
        l1[(GUEST_HIGH_GIB + k) as usize] = l1_guest_entry(GUEST_HIGH_GIB + k);
        k += 1;
    }
}

// ---------------------------------------------------------- hardware model

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum El {
    /// A Cell.
    El0,
    /// The kernel.
    El1,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    Read,
    Write,
    Execute,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Walk {
    /// The access is allowed and reaches this physical address.
    Allowed { pa: u64, device: bool },
    /// The MMU raises a fault.
    Fault,
    /// The tables point somewhere this model does not follow (a table
    /// descriptor other than the known level 2 table, or a level 3 table).
    Unknown,
}

/// How the MMU translates `va` for an access, with the tables in `l1` and
/// `l2` (which lives at `l2_table_pa`). A model of the Arm architecture
/// (ARM DDI 0487, D8: stage 1 translation, VMSAv8-64), restricted to what
/// gen uses: no TTBR1, no hierarchical permissions, no level 3.
pub fn walk(l1: &[u64; 512], l2: &[u64; 512], l2_table_pa: u64, va: u64, el: El, access: Access) -> Walk {
    if va >= VA_LIMIT {
        return Walk::Fault; // outside T0SZ = 25; TTBR1 walks are disabled
    }
    const OA_MASK: u64 = 0x0000_ffff_ffff_f000; // output address bits [47:12]
    let d1 = l1[((va >> 30) & 0x1ff) as usize];
    let (desc, block_size) = match d1 & 0b11 {
        0b01 => (d1, BLOCK_1G),
        0b11 => {
            if d1 & OA_MASK != l2_table_pa {
                return Walk::Unknown;
            }
            let d2 = l2[((va >> 21) & 0x1ff) as usize];
            match d2 & 0b11 {
                0b01 => (d2, BLOCK_2M),
                0b11 => return Walk::Unknown, // level 3 table
                _ => return Walk::Fault,
            }
        }
        _ => return Walk::Fault,
    };
    if desc & ACCESSED == 0 {
        return Walk::Fault; // access flag fault (no hardware AF update)
    }
    let ap = (desc >> 6) & 0b11;
    let el0_ok = ap & 0b01 != 0;
    let read_only = ap & 0b10 != 0;
    let allowed = match (el, access) {
        (El::El0, Access::Read) => el0_ok,
        (El::El0, Access::Write) => el0_ok && !read_only,
        (El::El0, Access::Execute) => el0_ok && desc & UXN == 0,
        (El::El1, Access::Read) => true,
        (El::El1, Access::Write) => !read_only,
        (El::El1, Access::Execute) => desc & PXN == 0,
    };
    if !allowed {
        return Walk::Fault;
    }
    let base = desc & OA_MASK & !(block_size - 1);
    let device = (desc >> 2) & 0b111 == 0; // MAIR index 0
    Walk::Allowed { pa: base | (va & (block_size - 1)), device }
}

// ------------------------------------------------------------- system calls

/// Does `[ptr, ptr + len)` lie entirely inside the user window? The kernel
/// borrows a Cell's buffer only if this says yes.
pub fn user_range_ok(ptr: u64, len: u64) -> bool {
    ptr >= USER_WINDOW
        && len <= USER_WINDOW_SIZE
        && ptr.checked_add(len).is_some_and(|end| end <= USER_WINDOW_END)
}

/// May the running Cell call `id`? Only Functions named in its grants.
pub fn granted<S: AsRef<str>>(id: &str, grants: &[S]) -> bool {
    grants.iter().any(|g| g.as_ref() == id)
}

/// Exception class of an exception taken from AArch64 EL0 by `svc`.
pub const EC_SVC64: u64 = 0x15;

/// What the kernel does with a synchronous exception from a Cell.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trap {
    /// A system call with this number (x8).
    Syscall(u64),
    /// Anything else: the Cell is stopped.
    Fault { class: u64 },
}

pub fn classify(esr: u64, x8: u64) -> Trap {
    let class = (esr >> 26) & 0x3f;
    if class == EC_SVC64 { Trap::Syscall(x8) } else { Trap::Fault { class } }
}

// Cell system call numbers and errors. The Cell prompt promises that a
// result at or above `ERR_MIN` is an error.
pub const SYS_EXIT: u64 = 0;
pub const SYS_LOG: u64 = 1;
pub const SYS_CALL: u64 = 2;
pub const ERR_MIN: u64 = 0xffff_ffff_ffff_fff0;
pub const ERR_BAD_BUFFER: u64 = u64::MAX;
pub const ERR_NO_SUCH_CALL: u64 = u64::MAX - 1;
pub const ERR_NOT_GRANTED: u64 = u64::MAX - 2;
pub const ERR_NOT_FOUND: u64 = u64::MAX - 3;
pub const ERR_BAD_ARGUMENT: u64 = u64::MAX - 4;
pub const ERR_OUT_TOO_SMALL: u64 = u64::MAX - 5;
/// The user has not allowed the callee's package (kernel/src/permission.rs).
pub const ERR_DENIED: u64 = u64::MAX - 6;

/// The permission part of `call`: given the Cell's buffers and grants and
/// the length of the callee's result (`None` if it failed), what does the
/// system call return? Mirrors `cell::call`, which delegates to this.
pub fn call_decision<S: AsRef<str>>(
    id: Option<&str>,
    buffers_ok: bool,
    grants: &[S],
    result_len: Option<u64>,
    out_cap: u64,
) -> CallStep {
    let Some(id) = id else { return CallStep::Return(ERR_BAD_BUFFER) };
    if !buffers_ok {
        return CallStep::Return(ERR_BAD_BUFFER);
    }
    if !granted(id, grants) {
        return CallStep::Return(ERR_NOT_GRANTED);
    }
    match result_len {
        None => CallStep::Invoke,
        Some(len) if len <= out_cap => CallStep::Return(len),
        Some(_) => CallStep::Return(ERR_OUT_TOO_SMALL),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CallStep {
    /// Run the callee, then decide again with its result length.
    Invoke,
    Return(u64),
}

/// Get the user window ready for the next Cell: every byte zero, except the
/// Cell's code at the start and its arguments at `args_at`. Nothing a
/// previous Cell left (results, stack, data) survives into the next one,
/// as hardened allocators zero memory on free (docs/prior-art.md, A7).
/// `cell.rs` calls this on the real window; the harness below on small ones.
pub fn fresh_window(window: &mut [u8], code: &[u8], args_at: usize, args: &[u8]) {
    window.fill(0);
    window[..code.len()].copy_from_slice(code);
    window[args_at..args_at + args.len()].copy_from_slice(args);
}

// ------------------------------------------------------------- CPU and FP

/// How long a Cell may run, in kernel timer ticks (10 Hz): 2 seconds. Every
/// sandbox that runs untrusted code bounds it somehow (eBPF's verifier
/// proves termination, WebAssembly engines meter fuel, seL4 gives threads
/// time budgets); gen stops a Cell at the first tick past its budget.
pub const CELL_BUDGET_TICKS: u64 = 20;

/// On a timer interrupt taken while a Cell runs: has it used its budget?
/// `started` and `now` are tick counts, which may wrap.
pub const fn over_budget(started: u64, now: u64, budget: u64) -> bool {
    now.wrapping_sub(started) >= budget
}

/// CPACR_EL1 as the kernel sets it: FPEN = 0b01, so the kernel may use
/// FP/SIMD but any FP/SIMD instruction at EL0 traps (exception class 0x07).
/// The kernel does not save or clear v0..v31 for Cells, so a Cell that could
/// read them would see the kernel's data and could have its own values
/// changed by an interrupt.
pub const CPACR_EL1: u64 = 0b01 << 20;
pub const EC_FP_ACCESS: u64 = 0x07;

/// Does an FP/SIMD access at `el` trap, with this CPACR_EL1 value?
/// (Arm ARM D19.2: CPACR_EL1.FPEN, bits [21:20].)
pub const fn fp_traps(cpacr: u64, el: El) -> bool {
    match ((cpacr >> 20) & 0b11, el) {
        (0b11, _) => false,
        (0b01, El::El1) => false,
        _ => true,
    }
}

// ----------------------------------------------------------- Cell layout

/// While a Cell runs, the user window holds:
///   [0, 1 MiB)            code
///   [1 MiB, +64 KiB)      arguments (JSON)
///   [+64 KiB, +64 KiB)    result buffer
///   ... stack, growing down from the top of the window
pub const CODE_MAX: u64 = 1024 * 1024;
pub const ARGS_AT: u64 = USER_WINDOW + CODE_MAX;
pub const IO_SIZE: u64 = 64 * 1024;
pub const OUT_AT: u64 = ARGS_AT + IO_SIZE;
pub const STACK_TOP: u64 = USER_WINDOW_END;

// ================================================================= proofs

#[cfg(kani)]
mod proofs {
    use super::*;

    const L2_PA: u64 = RAM_START + 0x10_0000; // any page-aligned kernel address

    /// The tables with any number of high guest GiBs gen may find.
    fn tables() -> ([u64; 512], [u64; 512]) {
        tables_with(kani::any())
    }

    fn tables_with(gibs: u64) -> ([u64; 512], [u64; 512]) {
        let mut l1 = [0; 512];
        let mut l2 = [0; 512];
        build_tables(&mut l1, &mut l2, L2_PA, gibs);
        (l1, l2)
    }

    fn any_access() -> Access {
        match kani::any::<u8>() % 3 {
            0 => Access::Read,
            1 => Access::Write,
            _ => Access::Execute,
        }
    }

    fn in_window(a: u64) -> bool {
        (USER_WINDOW..USER_WINDOW_END).contains(&a)
    }

    /// A Cell can read, write or execute an address only if it is in the
    /// user window, and then it reaches that same physical address.
    #[kani::proof]
    fn cell_reaches_only_the_user_window() {
        let (l1, l2) = tables();
        let va: u64 = kani::any();
        let access = any_access();
        match walk(&l1, &l2, L2_PA, va, El::El0, access) {
            Walk::Allowed { pa, device } => {
                kani::cover!(true);
                assert!(in_window(va));
                assert!(pa == va);
                assert!(!device);
            }
            Walk::Fault => kani::cover!(true),
            Walk::Unknown => panic!("the kernel's tables are outside the model"),
        }
    }

    /// Every address in the user window is fully usable by a Cell.
    #[kani::proof]
    fn user_window_is_usable() {
        let (l1, l2) = tables();
        let va: u64 = kani::any();
        kani::assume(in_window(va));
        kani::cover!(va == USER_WINDOW);
        kani::cover!(va == USER_WINDOW_END - 1);
        let access = any_access();
        assert!(walk(&l1, &l2, L2_PA, va, El::El0, access) == Walk::Allowed { pa: va, device: false });
    }

    /// The kernel never executes from the user window, so a Cell cannot
    /// get its code run with kernel privileges by jumping the kernel there.
    #[kani::proof]
    fn kernel_never_executes_cell_memory() {
        let (l1, l2) = tables();
        let va: u64 = kani::any();
        kani::assume(in_window(va));
        kani::cover!(true);
        assert!(walk(&l1, &l2, L2_PA, va, El::El1, Access::Execute) == Walk::Fault);
    }

    /// The kernel can still use all of RAM and the devices: identity mapped,
    /// readable and writable; MMIO is device memory and never executable.
    #[kani::proof]
    fn kernel_keeps_ram_and_devices() {
        let (l1, l2) = tables();
        let va: u64 = kani::any();
        let device = is_device(va);
        kani::assume(device || (va >= RAM_START && va < RAM_START + RAM_SIZE));
        let write = kani::any::<bool>();
        let access = if write { Access::Write } else { Access::Read };
        kani::cover!(device);
        kani::cover!(!device);
        assert!(walk(&l1, &l2, L2_PA, va, El::El1, access) == Walk::Allowed { pa: va, device });
        if device {
            assert!(walk(&l1, &l2, L2_PA, va, El::El1, Access::Execute) == Walk::Fault);
        }
    }

    /// Guest RAM is data to the kernel: readable and writable, never
    /// executable, so nothing a guest writes runs with gen's privileges.
    /// (Cells cannot reach it: `cell_reaches_only_the_user_window`.)
    #[kani::proof]
    fn guest_ram_is_kernel_data() {
        let gibs: u64 = kani::any();
        kani::assume(gibs <= GUEST_HIGH_GIBS_MAX);
        let (l1, l2) = tables_with(gibs);
        let va: u64 = kani::any();
        kani::assume((va >= GUEST_RAM_START && va < GUEST_RAM_END) || in_guest_high(va, gibs));
        kani::cover!(va == GUEST_RAM_START);
        kani::cover!(va == GUEST_RAM_END - 1);
        kani::cover!(va == GUEST_HIGH_START);
        kani::cover!(gibs == GUEST_HIGH_GIBS_MAX && va == GUEST_HIGH_START + GUEST_HIGH_GIBS_MAX * BLOCK_1G - 1);
        let write = kani::any::<bool>();
        let access = if write { Access::Write } else { Access::Read };
        assert!(walk(&l1, &l2, L2_PA, va, El::El1, access) == Walk::Allowed { pa: va, device: false });
        assert!(walk(&l1, &l2, L2_PA, va, El::El1, Access::Execute) == Walk::Fault);
        assert!(walk(&l1, &l2, L2_PA, va, El::El0, any_access()) == Walk::Fault);
    }

    /// Nothing outside device space, RAM and guest RAM is mapped for
    /// anyone; in particular no more high guest GiBs than gen found.
    #[kani::proof]
    fn nothing_else_is_mapped() {
        let gibs: u64 = kani::any();
        let (l1, l2) = tables_with(gibs);
        let va: u64 = kani::any();
        let mapped = if gibs < GUEST_HIGH_GIBS_MAX { gibs } else { GUEST_HIGH_GIBS_MAX };
        kani::assume(!is_device(va) && !(va >= RAM_START && va < GUEST_RAM_END) && !in_guest_high(va, mapped));
        kani::cover!(va == GUEST_RAM_END);
        kani::cover!(gibs < GUEST_HIGH_GIBS_MAX && va == GUEST_HIGH_START + gibs * BLOCK_1G);
        kani::cover!(gibs > GUEST_HIGH_GIBS_MAX && va == GUEST_HIGH_START + GUEST_HIGH_GIBS_MAX * BLOCK_1G);
        let el = if kani::any() { El::El0 } else { El::El1 };
        assert!(walk(&l1, &l2, L2_PA, va, el, any_access()) == Walk::Fault);
    }

    /// `user_range_ok` accepts exactly the buffers inside the user window,
    /// including at the edges where `ptr + len` would overflow.
    #[kani::proof]
    fn user_range_check_is_exact() {
        let ptr: u64 = kani::any();
        let len: u64 = kani::any();
        let inside = (ptr as u128) >= USER_WINDOW as u128
            && (ptr as u128) + (len as u128) <= USER_WINDOW_END as u128;
        assert!(user_range_ok(ptr, len) == inside);
        kani::cover!(inside && ptr.checked_add(len) == Some(USER_WINDOW_END));
        kani::cover!(!inside && ptr.checked_add(len).is_none());
    }

    /// Every byte of a buffer that passes the check is one a Cell may write,
    /// so the kernel copying into it cannot touch kernel memory.
    #[kani::proof]
    fn checked_buffers_are_cell_memory() {
        let (l1, l2) = tables();
        let ptr: u64 = kani::any();
        let len: u64 = kani::any();
        let i: u64 = kani::any();
        kani::assume(user_range_ok(ptr, len) && i < len);
        kani::cover!(ptr + i == USER_WINDOW_END - 1);
        let walked = walk(&l1, &l2, L2_PA, ptr + i, El::El0, Access::Write);
        assert!(matches!(walked, Walk::Allowed { .. }));
    }

    /// Anything a Cell triggers other than `svc` stops it.
    #[kani::proof]
    fn only_svc_is_a_system_call() {
        let esr: u64 = kani::any();
        let x8: u64 = kani::any();
        match classify(esr, x8) {
            Trap::Syscall(n) => {
                kani::cover!(true);
                assert!((esr >> 26) & 0x3f == EC_SVC64);
                assert!(n == x8);
            }
            Trap::Fault { class } => {
                kani::cover!(true);
                assert!(class != EC_SVC64)
            }
        }
    }

    /// `call` never runs a Function that is not in the Cell's grants, and
    /// what it returns is either an error (>= ERR_MIN) or a length that
    /// fits the Cell's buffer.
    #[kani::proof]
    #[kani::unwind(16)]
    fn call_respects_grants() {
        const NAMES: [&str; 3] = ["clock#now", "dice#roll", "money#split"];
        let id = if kani::any() { Some(NAMES[kani::any::<usize>() % 3]) } else { None };
        let grants: &[&str] = match kani::any::<u8>() % 3 {
            0 => &[],
            1 => &["clock#now"],
            _ => &["clock#now", "money#split"],
        };
        let buffers_ok: bool = kani::any();
        let out_cap: u64 = kani::any();
        kani::assume(out_cap <= USER_WINDOW_SIZE);
        let result_len = if kani::any() { Some(kani::any::<u64>()) } else { None };
        match call_decision(id, buffers_ok, grants, result_len, out_cap) {
            CallStep::Invoke => {
                kani::cover!(true);
                let id = id.unwrap();
                assert!(buffers_ok && grants.contains(&id));
            }
            CallStep::Return(v) => {
                assert!(v >= ERR_MIN || v <= out_cap);
                if v < ERR_MIN {
                    kani::cover!(v == out_cap);
                    assert!(buffers_ok && grants.contains(&id.unwrap()));
                }
            }
        }
    }

    /// The error codes are all at or above ERR_MIN and distinct.
    #[kani::proof]
    fn errors_are_recognisable() {
        let errs = [ERR_BAD_BUFFER, ERR_NO_SUCH_CALL, ERR_NOT_GRANTED, ERR_NOT_FOUND, ERR_BAD_ARGUMENT, ERR_OUT_TOO_SMALL, ERR_DENIED];
        let i = kani::any::<usize>() % errs.len();
        let j = kani::any::<usize>() % errs.len();
        assert!(errs[i] >= ERR_MIN);
        assert!(i == j || errs[i] != errs[j]);
        kani::cover!(i != j);
        // A successful length can never look like an error.
        assert!(USER_WINDOW_SIZE < ERR_MIN);
    }

    /// The code, argument and result areas and the stack fit in the user
    /// window without overlapping.
    #[kani::proof]
    fn cell_time_is_bounded() {
        // Whatever tick a Cell starts on (the counter may wrap), it is
        // stopped exactly when it has run for its budget, not before.
        let started: u64 = kani::any();
        let ran: u64 = kani::any();
        let budget: u64 = kani::any();
        kani::assume(budget > 0);
        assert_eq!(over_budget(started, started.wrapping_add(ran), budget), ran >= budget);
        kani::cover!(ran == budget - 1);
        kani::cover!(ran == budget);
    }

    #[kani::proof]
    fn cells_cannot_use_fp_registers() {
        // A Cell never reaches v0..v31; the kernel still can.
        assert!(fp_traps(CPACR_EL1, El::El0));
        assert!(!fp_traps(CPACR_EL1, El::El1));
        // And any FP trap from a Cell stops it, like every non-svc trap.
        let iss: u64 = kani::any();
        kani::assume(iss < (1 << 25));
        kani::cover!(true);
        let esr = (EC_FP_ACCESS << 26) | iss;
        assert_eq!(classify(esr, kani::any()), Trap::Fault { class: EC_FP_ACCESS });
    }

    #[kani::proof]
    fn cell_layout_fits_the_window() {
        kani::cover!(true); // constants only: nothing to be vacuous about
        assert!(USER_WINDOW + CODE_MAX <= ARGS_AT);
        assert!(ARGS_AT + IO_SIZE <= OUT_AT);
        assert!(OUT_AT + IO_SIZE < STACK_TOP);
        assert!(STACK_TOP == USER_WINDOW_END);
        assert!(STACK_TOP % 16 == 0);
        assert!(user_range_ok(USER_WINDOW, CODE_MAX));
        assert!(user_range_ok(ARGS_AT, IO_SIZE));
        assert!(user_range_ok(OUT_AT, IO_SIZE));
    }

    /// Whatever the window held before, after `fresh_window` each byte is
    /// the new Cell's code, its arguments, or zero.
    #[kani::proof]
    #[kani::unwind(10)]
    fn cells_start_with_a_clean_window() {
        const N: usize = 8;
        const ARGS: usize = 4;
        let mut window: [u8; N] = kani::any(); // a previous Cell's leftovers
        let code: [u8; 3] = kani::any();
        let args: [u8; 3] = kani::any();
        let code_len = kani::any::<usize>() % 4;
        let args_len = kani::any::<usize>() % 4;
        fresh_window(&mut window, &code[..code_len], ARGS, &args[..args_len]);
        let i = kani::any::<usize>() % N;
        kani::cover!(window[N - 1] == 0 && args_len == 3);
        if i < code_len {
            assert!(window[i] == code[i]);
        } else if i >= ARGS && i < ARGS + args_len {
            assert!(window[i] == args[i - ARGS]);
        } else {
            kani::cover!(i == ARGS - 1);
            assert!(window[i] == 0);
        }
    }
}
