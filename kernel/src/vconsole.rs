//! A virtio console that gen gives a guest: the guest's end of the
//! provider link (docs/providers.md, stage 3).
//!
//! One port and no features but VERSION_1, so Linux shows it as
//! `/dev/hvc0`. Bytes the guest writes go to `Pipe::from_guest`; bytes gen
//! puts in `Pipe::to_guest` go into the buffers the guest posts.

use alloc::collections::VecDeque;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::vdev::Backend;
use crate::vqueue::{read_guest, write_guest, Queue};

/// The most gen keeps from a guest that writes and never reads.
const FROM_GUEST_MAX: usize = 1 << 20;

#[derive(Default)]
pub struct Pipe {
    pub to_guest: VecDeque<u8>,
    pub from_guest: Vec<u8>,
}

pub struct VirtioConsole {
    pub pipe: Rc<RefCell<Pipe>>,
}

impl Backend for VirtioConsole {
    fn device_id(&self) -> u16 {
        3
    }

    fn num_queues(&self) -> usize {
        2 // 0: receive (to the guest), 1: transmit
    }

    fn process(&mut self, queues: &mut [Queue], _q: Option<usize>) -> Option<bool> {
        let mut pipe = self.pipe.borrow_mut();
        let mut used = false;
        // The guest sent bytes: take every buffer it made available.
        let tx = &mut queues[1];
        while let Some(head) = tx.next_available()? {
            for b in tx.chain(head)? {
                if b.writable || b.len as usize > FROM_GUEST_MAX {
                    return None;
                }
                let mut data = alloc::vec![0; b.len as usize];
                read_guest(b.addr, &mut data)?;
                if pipe.from_guest.len() + data.len() <= FROM_GUEST_MAX {
                    pipe.from_guest.extend_from_slice(&data);
                }
            }
            tx.put_used(head, 0)?;
            used = true;
        }
        // Fill the receive buffers the guest posted.
        let rx = &mut queues[0];
        while !pipe.to_guest.is_empty() {
            let Some(head) = rx.next_available()? else { break };
            let mut written = 0u32;
            for b in rx.chain(head)? {
                if !b.writable {
                    return None;
                }
                let n = (b.len as usize).min(pipe.to_guest.len());
                let chunk: Vec<u8> = pipe.to_guest.drain(..n).collect();
                write_guest(b.addr, &chunk)?;
                written += n as u32;
                if pipe.to_guest.is_empty() {
                    break;
                }
            }
            rx.put_used(head, written)?;
            used = true;
        }
        Some(used)
    }
}
