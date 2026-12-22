//! Randomness for keys, from hardware only: the CPU's own generator
//! (FEAT_RNG), virtio-rng (QEMU), or the firmware's true random number
//! service (Arm DEN0098, phones). Without any of them nothing that needs
//! secrets runs, instead of running with guessable ones.
//!
//! The Pixel 8's firmware takes 62 ms for each number, which made every
//! page wait more than a second. There it only seeds a generator (drbg.rs),
//! again every hour of use or mebibyte.

use zeroize::Zeroizing;

use crate::drbg::{Generator, SEED};
use crate::virtio::{Buf, Device, Queue};

const DEVICE_RNG: u32 = 4;

enum Source {
    Cpu,
    Virtio(Device, Queue),
    Firmware(Option<Seeded>),
}

/// A generator, when it was last seeded, and what it gave since.
struct Seeded {
    generator: Generator,
    at: u64,
    given: usize,
}

const SEED_SECONDS: u64 = 3600;
const SEED_BYTES: usize = 1 << 20;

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
                    Some(Source::Firmware(_)) => "the firmware's generator",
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
    has_firmware().then_some(Source::Firmware(None))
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

/// Does the firmware have the TRNG service?
fn has_firmware() -> bool {
    const TRNG_VERSION: u64 = 0x8400_0050;
    // Only where gen has EL2 is there certainly a monitor below it that
    // answers (QEMU `virt` without one would take an undefined exception).
    !crate::board::CAN_EXIT
        && crate::hyp::available()
        && (crate::hyp::smc([TRNG_VERSION, 0, 0, 0, 0])[0] as i32) >= 0x1_0000
}

/// 192 random bits from the firmware, the most one call gives: TRNG_RND64.
fn firmware() -> Option<Zeroizing<[u8; 24]>> {
    const TRNG_RND64: u64 = 0xc400_0053;
    for _ in 0..1000 {
        let [status, words @ ..] = crate::hyp::smc([TRNG_RND64, 192, 0, 0, 0]);
        match status as i64 {
            0 => {
                let mut bytes = Zeroizing::new([0; 24]);
                for (b, w) in bytes.chunks_mut(8).zip(words) {
                    b.copy_from_slice(&w.to_le_bytes());
                }
                return Some(bytes);
            }
            -3 => core::hint::spin_loop(), // no entropy yet
            _ => return None,
        }
    }
    None
}

/// The generator, seeded lately. No seed, no generator: an old one does not
/// go on when the hardware fails.
fn seeded(state: &mut Option<Seeded>) -> Option<&mut Seeded> {
    let now = crate::timer::ticks();
    let fresh = |s: &Seeded| now - s.at < SEED_SECONDS * crate::timer::TICK_HZ && s.given < SEED_BYTES;
    if !state.as_ref().is_some_and(fresh) {
        let mut seed = Zeroizing::new([0; SEED]);
        for chunk in seed.chunks_mut(24) {
            chunk.copy_from_slice(&firmware()?[..chunk.len()]);
        }
        let generator = match state.take() {
            Some(mut s) => {
                s.generator.reseed(&seed);
                s.generator
            }
            None => Generator::new(&seed),
        };
        *state = Some(Seeded { generator, at: now, given: 0 });
    }
    state.as_mut()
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
        Source::Cpu => {
            for chunk in out.chunks_mut(8) {
                chunk.copy_from_slice(&cpu().ok_or(NONE)?.to_le_bytes()[..chunk.len()]);
            }
        }
        Source::Firmware(state) => {
            let s = seeded(state).ok_or(NONE)?;
            s.generator.fill(out);
            s.given += out.len();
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
