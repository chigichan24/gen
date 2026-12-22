//! Run a model on this computer, to compare with other runtimes and to
//! measure: `run MODEL.gguf CORES SYSTEM_FILE TEXT...` (TEXTs alternate
//! user, assistant, user...). GEN_TOKENS=1 prints the prompt's token ids,
//! GEN_TOP=1 what the model finds likeliest after it (id and logarithm of
//! the probability) in place of a reply.

use gen_llm::{Pool, Session};
use std::io::Write;
use std::sync::{Arc, Barrier, Mutex};
use std::time::Instant;

type Job = &'static (dyn Fn(usize) + Sync);

/// Threads that wait for work.
struct Threads {
    job: Arc<Mutex<Option<Job>>>,
    start: Arc<Barrier>,
    done: Arc<Barrier>,
    count: usize,
}

impl Threads {
    fn new(count: usize) -> Self {
        let t = Threads {
            job: Arc::new(Mutex::new(None)),
            start: Arc::new(Barrier::new(count)),
            done: Arc::new(Barrier::new(count)),
            count,
        };
        for i in 1..count {
            let (job, start, done) = (t.job.clone(), t.start.clone(), t.done.clone());
            std::thread::spawn(move || {
                loop {
                    start.wait();
                    let j = job.lock().unwrap().unwrap();
                    j(i);
                    done.wait();
                }
            });
        }
        t
    }
}

impl Pool for Threads {
    fn cores(&self) -> usize {
        self.count
    }
    fn run(&self, job: &(dyn Fn(usize) + Sync)) {
        // SAFETY: `done` keeps this call from returning before every
        // thread is finished with `job`.
        *self.job.lock().unwrap() = Some(unsafe { std::mem::transmute::<&(dyn Fn(usize) + Sync), Job>(job) });
        self.start.wait();
        job(0);
        self.done.wait();
    }
}

fn cpu() -> gen_llm::quant::Cpu {
    #[cfg(target_arch = "aarch64")]
    return gen_llm::quant::Cpu {
        dotprod: std::arch::is_aarch64_feature_detected!("dotprod"),
        i8mm: std::arch::is_aarch64_feature_detected!("i8mm") && std::env::var("GEN_NO_I8MM").is_err(),
    };
    #[cfg(not(target_arch = "aarch64"))]
    gen_llm::quant::Cpu::default()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file: &'static [u8] = Vec::leak(std::fs::read(&args[0]).expect("the model"));
    let pool = Threads::new(args[1].parse().expect("cores"));
    let system = std::fs::read_to_string(&args[2]).unwrap_or_default();
    let memory: &'static mut [u8] = Vec::leak(vec![0; 256 << 20]);
    let start = Instant::now();
    let mut s = Session::new(file, memory, 4096, cpu()).unwrap();
    eprintln!("loaded in {:.2} s, {:?}", start.elapsed().as_secs_f32(), cpu());
    let turns = args[3..].iter().enumerate().map(|(i, t)| (if i % 2 == 0 { "user" } else { "assistant" }, t.as_str()));
    let prompt = s.prompt(&system, turns);
    if std::env::var("GEN_TOKENS").is_ok() {
        println!("{prompt:?}");
    }
    let start = Instant::now();
    let warm = s.warm(&pool, &system).unwrap();
    let t = start.elapsed().as_secs_f32();
    eprintln!("read {warm} tokens of system prompt in {t:.2} s ({:.1}/s)", warm as f32 / t);
    if std::env::var("GEN_TOP").is_ok() {
        s.reply(&pool, &prompt, 1, |_| false).unwrap();
        let all = s.logits();
        let most = all.iter().copied().fold(f32::MIN, f32::max);
        let sum = most + all.iter().map(|l| (l - most).exp()).sum::<f32>().ln();
        let mut top: Vec<(usize, f32)> = all.iter().map(|l| l - sum).enumerate().collect();
        top.sort_by(|a, b| b.1.total_cmp(&a.1));
        println!("{:?}", &top[..10]);
        return;
    }
    let start = Instant::now();
    let mut first = None;
    let mut shown = 0;
    let (_, stop, cost) = s
        .reply(&pool, &prompt, 400, |text| {
            first.get_or_insert_with(|| start.elapsed().as_secs_f32());
            print!("{}", &text[shown..]);
            shown = text.len();
            std::io::stdout().flush().unwrap();
            true
        })
        .unwrap();
    let (first, all) = (first.unwrap_or(0.0), start.elapsed().as_secs_f32());
    println!();
    eprintln!("{stop:?} {cost:?}: first token {first:.2} s, then {:.1}/s", (cost.written.max(2) - 1) as f32 / (all - first));
}
