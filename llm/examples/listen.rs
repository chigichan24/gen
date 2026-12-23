//! Write down speech on this computer, to compare with other runtimes and
//! to measure: `listen MODEL.gguf EARS.gguf CORES FILE.wav...` (16 kHz, mono,
//! 16 bit). The sound is heard in pieces of GEN_PIECE ms (200), as in gen.

use gen_llm::{Gguf, Session};
use std::time::Instant;

mod threads;
use threads::{Threads, cpu};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file = |path: &String| -> &'static [u8] { Vec::leak(std::fs::read(path).expect("a model")) };
    let pool = Threads::new(args[2].parse().expect("cores"));
    let memory: &'static mut [u8] = Vec::leak(vec![0; 400 << 20]);
    let mut s = Session::new(file(&args[0]), memory, 4096, cpu()).unwrap();
    s.open_ears(&Gguf::parse(file(&args[1])).unwrap()).unwrap();
    let piece = std::env::var("GEN_PIECE").map_or(200, |p| p.parse().unwrap()) * 16;
    s.listen(&pool).unwrap();
    for path in &args[3..] {
        let wav = std::fs::read(path).expect("a WAV file");
        let at = wav.windows(4).position(|w| w == b"data").expect("sound") + 8;
        let samples: Vec<i16> = wav[at..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        s.listen(&pool).unwrap();
        let start = Instant::now();
        for part in samples.chunks(piece) {
            s.hear(&pool, part).unwrap();
        }
        let heard = start.elapsed().as_secs_f32();
        let text = s.heard(&pool, |_| {}).unwrap();
        println!("{path}: {text}");
        let seconds = samples.len() as f32 / 16000.0;
        eprintln!("{seconds:.1} s of sound: {heard:.2} s while it was spoken, {:.2} s after", start.elapsed().as_secs_f32() - heard);
    }
}
