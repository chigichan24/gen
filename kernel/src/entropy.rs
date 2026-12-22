//! Randomness for keys, from hardware only: the CPU's own generator
//! (FEAT_RNG), virtio-rng (QEMU), or the firmware's true random number
//! service (Arm DEN0098, phones). Without any of them nothing that needs
//! secrets runs, instead of running with guessable ones.

use crate::virtio::{Buf, Device, Queue};

const DEVICE_RNG: u32 = 4;

enum Source {
    Cpu,
    Virtio(Device, Queue),
    Firmware,
}

static mut SOURCE: Option<Source> = None;

fn source() -> Option<&'static mut Source> {
    // SAFETY: one core runs kernel code, and never from an interrupt here.
    unsafe {
        let source = &mut *(&raw mut SOURCE);
        if source.is_none() {
            *source = find();
            crate::println!(
                "gen: randomness: {}",
                match source {
                    Some(Source::Cpu) => "the CPU's generator",
                    Some(Source::Virtio(..)) => "virtio-rng",
                    Some(Source::Firmware) => "the firmware's generator",
                    None => "none",
                }
            );
        }
        source.as_mut()
    }
}

fn find() -> Option<Source> {
    let isar0: u64;
    // SAFETY: reading an ID register has no side effects.
    unsafe { core::arch::asm!("mrs {}, id_aa64isar0_el1", out(reg) isar0) };
    if isar0 >> 60 != 0 {
        return Some(Source::Cpu);
    }
    if let Some(device) = Device::find(DEVICE_RNG) {
        device.begin_init();
        let queue = device.queue(0, 4);
        device.finish_init();
        return Some(Source::Virtio(device, queue));
    }
    firmware(8).map(|_| Source::Firmware)
}

/// A random word from the CPU. It may be out of numbers for a moment.
fn cpu() -> Option<u64> {
    for _ in 0..1000 {
        let (value, ok): (u64, u64);
        // SAFETY: RNDR (s3_3_c2_c4_0) exists: `find` checked FEAT_RNG. It
        // sets Z when it has no number.
        unsafe { core::arch::asm!("mrs {v}, s3_3_c2_c4_0", "cset {ok}, ne", v = out(reg) value, ok = out(reg) ok) };
        if ok == 1 {
            return Some(value);
        }
        core::hint::spin_loop();
    }
    None
}

/// `n` (at most 8) random bytes from the firmware: TRNG_RND64.
fn firmware(n: usize) -> Option<[u8; 8]> {
    const TRNG_VERSION: u64 = 0x8400_0050;
    const TRNG_RND64: u64 = 0xc400_0053;
    // Only where gen has EL2 is there certainly a monitor below it that
    // answers (QEMU `virt` without one would take an undefined exception).
    if n > 8 || crate::board::CAN_EXIT || !crate::hyp::available() {
        return None;
    }
    if (crate::hyp::smc([TRNG_VERSION, 0, 0, 0, 0])[0] as i32) < 0x1_0000 {
        return None;
    }
    for _ in 0..1000 {
        let [status, _, _, low] = crate::hyp::smc([TRNG_RND64, 64, 0, 0, 0]);
        match status as i64 {
            0 => return Some(low.to_le_bytes()),
            -3 => core::hint::spin_loop(), // no entropy yet
            _ => return None,
        }
    }
    None
}

/// Fill `out` with random bytes, or fail; never with anything less.
pub fn fill(out: &mut [u8]) -> Result<(), &'static str> {
    const NONE: &str = "this device has no source of randomness";
    let source = source().ok_or(NONE)?;
    match source {
        Source::Virtio(device, queue) => {
            for chunk in out.chunks_mut(256) {
                let mut at = 0;
                while at < chunk.len() {
                    // The device may give fewer bytes than asked for.
                    let n = queue.request(device, &mut [Buf::In(&mut chunk[at..])]) as usize;
                    if n == 0 {
                        return Err(NONE);
                    }
                    at += n;
                }
            }
        }
        Source::Cpu | Source::Firmware => {
            for chunk in out.chunks_mut(8) {
                let word = match source {
                    Source::Cpu => cpu().map(u64::to_le_bytes),
                    _ => firmware(8),
                };
                chunk.copy_from_slice(&word.ok_or(NONE)?[..chunk.len()]);
            }
        }
    }
    Ok(())
}

pub fn u64() -> Result<u64, &'static str> {
    let mut b = [0; 8];
    fill(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

// Where the TLS client gets the randomness for its keys.
fn for_tls(out: &mut [u8]) -> Result<(), getrandom::Error> {
    fill(out).map_err(|_| getrandom::Error::from(core::num::NonZeroU32::new(getrandom::Error::CUSTOM_START).unwrap()))
}
getrandom::register_custom_getrandom!(for_tls);
