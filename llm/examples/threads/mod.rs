//! This computer's cores, for the examples.

use gen_llm::Pool;
use std::sync::{Arc, Barrier, Mutex};

type Job = &'static (dyn Fn(usize) + Sync);

/// Threads that wait for work.
pub struct Threads {
    job: Arc<Mutex<Option<Job>>>,
    start: Arc<Barrier>,
    done: Arc<Barrier>,
    count: usize,
}

impl Threads {
    pub fn new(count: usize) -> Self {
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

pub fn cpu() -> gen_llm::quant::Cpu {
    #[cfg(target_arch = "aarch64")]
    return gen_llm::quant::Cpu {
        dotprod: std::arch::is_aarch64_feature_detected!("dotprod"),
        i8mm: std::arch::is_aarch64_feature_detected!("i8mm") && std::env::var("GEN_NO_I8MM").is_err(),
    };
    #[cfg(not(target_arch = "aarch64"))]
    gen_llm::quant::Cpu::default()
}
