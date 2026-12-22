//! Many random bytes from few: a generator with fast key erasure
//! (https://blog.cr.yp.to/20170723-random.html), for hardware that is slow
//! to give them. The key is all it knows. Each request makes a stream of
//! ChaCha20 from the key; the stream's first 32 bytes replace the key and
//! the rest go to the caller. So who learns the key later cannot tell what
//! came before, and who learns an output cannot tell the others.
//!
//! Nothing here is random by itself: `entropy.rs` seeds it from hardware.

use chacha20::cipher::{KeyIvInit, StreamCipher};
use chacha20::ChaCha20;
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

/// Bytes of hardware randomness a seed needs: a key's worth.
pub const SEED: usize = 32;

pub struct Generator {
    key: [u8; 32],
}

impl Generator {
    /// From a seed, every bit of it from hardware.
    pub fn new(seed: &[u8; SEED]) -> Generator {
        let mut g = Generator { key: [0; 32] };
        g.reseed(seed);
        g
    }

    /// Mix in another seed. The generator is then at least as hard to guess
    /// as the better of the two: its old key, or the seed.
    pub fn reseed(&mut self, seed: &[u8; SEED]) {
        let mut hash = Sha256::new();
        hash.update(b"gen: seed");
        hash.update(self.key);
        hash.update(seed);
        self.key = hash.finalize().into();
    }

    pub fn fill(&mut self, out: &mut [u8]) {
        // The key serves one stream only, so the nonce may stay the same.
        let mut stream = ChaCha20::new(&self.key.into(), &[0; 12].into());
        self.key.zeroize();
        stream.apply_keystream(&mut self.key);
        out.fill(0);
        stream.apply_keystream(out);
    }
}

impl Drop for Generator {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    /// RFC 8439, A.1, test vectors 1 and 2: the stream of the zero key.
    #[test]
    fn known_stream() {
        let mut g = Generator { key: [0; 32] };
        let mut out = [1; 96];
        g.fill(&mut out);
        assert_eq!(g.key[..], hex("76b8e0ada0f13d90405d6ae55386bd28bdd219b8a08ded1aa836efcc8b770dc7"));
        assert_eq!(
            out[..],
            hex("da41597c5157488d7724e03fb8d84a376a43b8f41518a11cc387b669b2ee6586\
                 9f07e7be5551387a98ba977c732d080dcb0f29a048e3656912c6533e32ee7aed\
                 29b721769ce64e43d57133b074d839d531ed1f28510afb45ace10a1f4b794d6f")
        );
    }

    /// Two requests are two keys: nothing repeats, and the second stream is
    /// the first one's new key's.
    #[test]
    fn the_key_is_erased() {
        let mut g = Generator { key: [0; 32] };
        let (mut a, mut b, mut c) = ([0; 32], [0; 32], [0; 32]);
        g.fill(&mut a);
        let next = g.key;
        g.fill(&mut b);
        Generator { key: next }.fill(&mut c);
        assert_ne!(a, b);
        assert_eq!(b, c);
        assert_ne!(g.key, next);
    }

    #[test]
    fn seeds_change_everything() {
        let first = |g: &mut Generator| {
            let mut b = [0; 32];
            g.fill(&mut b);
            b
        };
        let (mut a, mut b) = (Generator::new(&[1; SEED]), Generator::new(&[1; SEED]));
        assert_eq!(first(&mut a), first(&mut b));
        assert_ne!(first(&mut a), first(&mut Generator::new(&[2; SEED])));
        // The old key still counts after a reseed, and so does the seed.
        let mut c = Generator::new(&[2; SEED]);
        first(&mut b);
        for g in [&mut a, &mut c] {
            g.reseed(&[3; SEED]);
        }
        b.reseed(&[4; SEED]);
        let (a, b, c) = (first(&mut a), first(&mut b), first(&mut c));
        assert!(a != b && a != c && b != c);
    }

    #[test]
    fn any_length() {
        for n in [0, 1, 7, 31, 33, 64, 65, 1000] {
            let mut long = vec![0; 1000];
            let mut short = vec![0; n];
            Generator::new(&[9; SEED]).fill(&mut long);
            Generator::new(&[9; SEED]).fill(&mut short);
            assert_eq!(short, long[..n]);
        }
    }
}
