//! Host build of the kernel's pure isolation rules, for Kani and tests.
//! The source is the kernel's own file, not a copy.

#[path = "../../kernel/src/isolation.rs"]
pub mod isolation;

#[path = "../../kernel/src/stage2.rs"]
pub mod stage2;

extern crate alloc;

#[path = "../../kernel/src/permission.rs"]
pub mod permission;

#[path = "../../kernel/src/goodix_proto.rs"]
pub mod goodix_proto;

#[cfg(test)]
mod goodix_tests {
    use super::goodix_proto::*;

    fn with_checksum(mut body: Vec<u8>) -> Vec<u8> {
        let sum = body.iter().fold(0u16, |s, &b| s.wrapping_add(b as u16));
        body.extend_from_slice(&sum.to_le_bytes());
        body
    }

    #[test]
    fn frames() {
        assert_eq!(write_frame(0x10000, &[0xAA, 0xBB]), [0xF0, 0, 1, 0, 0, 0xAA, 0xBB]);
        assert_eq!(read_frame(0x10070, 2), [0xF1, 0, 1, 0, 0x70, 0xFF, 0xFF, 0xFF, 0, 0]);
    }

    #[test]
    fn checksums() {
        assert!(checksum_ok(&with_checksum(vec![1, 2, 3])));
        assert!(!checksum_ok(&[1, 2, 3, 7, 0]));
        assert!(!checksum_ok(&[0; 8]));
        assert!(!checksum_ok(&[0xFF; 8]));
    }

    /// An IC info block laid out as Google's convert_ic_info reads it.
    fn ic_info(rates: usize) -> Vec<u8> {
        let mut d = vec![0u8; 2 + 16 + 10 + 4];
        for n in [rates, 2, 1, 1, 0] {
            d.push(n as u8);
            d.extend(core::iter::repeat_n(0x11, 2 * n));
        }
        let mut misc = vec![0u8; 122];
        misc[0..4].copy_from_slice(&0x10174u32.to_le_bytes());
        misc[44..48].copy_from_slice(&0x10308u32.to_le_bytes());
        misc[50..52].copy_from_slice(&8u16.to_le_bytes());
        misc[110..114].copy_from_slice(&0x10170u32.to_le_bytes());
        d.extend(misc);
        let mut other = vec![0u8; 20];
        other[16..18].copy_from_slice(&1079u16.to_le_bytes());
        other[18..20].copy_from_slice(&2399u16.to_le_bytes());
        d.extend(other);
        let len = (d.len() + 2) as u16;
        d[0..2].copy_from_slice(&len.to_le_bytes());
        with_checksum(d)
    }

    #[test]
    fn ic_info_walks_the_variable_lists() {
        for rates in [0, 3, 8] {
            let info = parse_ic_info(&ic_info(rates)).expect("parses");
            assert_eq!(info.cmd_addr, 0x10174);
            assert_eq!(info.touch_data_addr, 0x10308);
            assert_eq!(info.point_struct_len, 8);
            assert_eq!(info.esd_addr, 0x10170);
            assert_eq!((info.screen_max_x, info.screen_max_y), (1079, 2399));
        }
        let mut bad = ic_info(2);
        bad[40] ^= 1;
        assert_eq!(parse_ic_info(&bad), None);
        assert_eq!(parse_ic_info(&ic_info(9)), None);
    }

    fn event(kind: u8, points: &[(u8, u16, u16)]) -> Vec<u8> {
        let head = with_checksum(vec![kind, 1, points.len() as u8, 0, 0, 0]);
        let mut body = Vec::new();
        for &(id, x, y) in points {
            body.push(id << 4);
            body.push(0);
            body.extend_from_slice(&x.to_le_bytes());
            body.extend_from_slice(&y.to_le_bytes());
            body.extend_from_slice(&[9, 0]);
        }
        let mut d = head;
        if !points.is_empty() {
            d.extend(with_checksum(body));
        }
        d.resize(8 + 8 * MAX_TOUCHES + 2, 0);
        d
    }

    #[test]
    fn events_become_taps() {
        let mut taps = Taps::default();
        let down = parse_event(&event(0x80, &[(0, 540, 1200), (1, 10, 20)]), 8);
        assert!(matches!(down, Event::Touch { count: 2, points } if points[0] == (0, 540, 1200) && points[1] == (1, 10, 20)));
        assert_eq!(taps.feed(&down), None);
        let moved = parse_event(&event(0x80, &[(0, 541, 1210)]), 8);
        assert_eq!(taps.feed(&moved), None);
        let up = parse_event(&event(0x80, &[]), 8);
        assert!(matches!(up, Event::Touch { count: 0, .. }));
        assert_eq!(taps.feed(&up), Some((541, 1210)));
        assert_eq!(taps.feed(&up), None);
        assert_eq!(parse_event(&[0; 90], 8), Event::None);
        let mut corrupt = event(0x80, &[(0, 1, 2)]);
        corrupt[10] ^= 0xff;
        assert_eq!(parse_event(&corrupt, 8), Event::Other);
        assert_eq!(parse_event(&event(0x40, &[]), 8), Event::Request(0));
    }

    /// Frames read from a Pixel 8 (Goodix Berlin, 14-byte records).
    #[test]
    fn pixel8_frames() {
        let down = [
            0x80, 0x02, 0x01, 0x00, 0x00, 0x10, 0x93, 0x00, 0x02, 0x00, 0x0e, 0x02, 0x68, 0x07, 0x00, 0x15, 0x15, 0x3e,
            0x00, 0x3e, 0x00, 0x00, 0x27, 0x01,
        ];
        let lift = [
            0x80, 0x04, 0x00, 0x00, 0x00, 0x30, 0xb4, 0x00, 0x10, 0x00, 0x0e, 0x02, 0x68, 0x07, 0x00, 0x15, 0x15, 0x5a,
            0x00, 0x5a, 0x00, 0x00, 0x5f, 0x01,
        ];
        let d = parse_event(&down, 14);
        assert!(matches!(d, Event::Touch { count: 1, points } if points[0] == (0, 526, 1896)));
        let mut taps = Taps::default();
        assert_eq!(taps.feed(&d), None);
        assert_eq!(taps.feed(&parse_event(&lift, 14)), Some((526, 1896)));
        // A tap shorter than a poll: only the lift frame is seen.
        let mut quick = Taps::default();
        assert_eq!(quick.feed(&parse_event(&lift, 14)), Some((526, 1896)));
    }
}

#[cfg(test)]
mod tests {
    use super::isolation::*;

    fn tables() -> ([u64; 512], [u64; 512]) {
        let (mut l1, mut l2) = ([0; 512], [0; 512]);
        build_tables(&mut l1, &mut l2, RAM_START + 0x10_0000, 2);
        (l1, l2)
    }

    #[test]
    fn spot_checks() {
        let (l1, l2) = tables();
        let w = |va, el, a| walk(&l1, &l2, RAM_START + 0x10_0000, va, el, a);
        assert_eq!(w(USER_WINDOW, El::El0, Access::Execute), Walk::Allowed { pa: USER_WINDOW, device: false });
        assert_eq!(w(USER_WINDOW - 1, El::El0, Access::Read), Walk::Fault);
        assert_eq!(w(0x0900_0000, El::El0, Access::Read), Walk::Fault); // UART
        assert_eq!(w(0x0900_0000, El::El1, Access::Write), Walk::Allowed { pa: 0x0900_0000, device: true });
        assert_eq!(w(USER_WINDOW, El::El1, Access::Execute), Walk::Fault);
        let high = GUEST_HIGH_START + BLOCK_1G + 5;
        assert_eq!(w(high, El::El1, Access::Write), Walk::Allowed { pa: high, device: false });
        assert_eq!(w(high, El::El1, Access::Execute), Walk::Fault);
        assert_eq!(w(high, El::El0, Access::Read), Walk::Fault);
        assert_eq!(w(GUEST_HIGH_START + 2 * BLOCK_1G, El::El1, Access::Read), Walk::Fault);
        assert!(!user_range_ok(u64::MAX, 2));
        assert!(user_range_ok(USER_WINDOW_END - 1, 1));
        assert!(!user_range_ok(USER_WINDOW_END - 1, 2));
    }

    /// EL2 maps exactly the device GiBs (never executable) and gen's RAM GiB.
    #[test]
    fn hyp_map() {
        let table = hyp_l1_table();
        for (gib, &entry) in table.iter().enumerate() {
            let gib = gib as u64;
            if DEVICE_GIBS.contains(&gib) {
                assert_eq!(entry, gib * BLOCK_1G | (1 << 54) | (1 << 10) | (1 << 6) | 1);
            } else if gib == RAM_GIB {
                assert_eq!(entry, RAM_START | (1 << 10) | (0b11 << 8) | (1 << 6) | (1 << 2) | 1);
            } else {
                assert_eq!(entry, 0, "GiB {gib}");
            }
        }
        // gen's saved contexts and low guest RAM sit in the RAM GiB.
        assert_eq!(GUEST_RAM_END - 1 >> 30, RAM_GIB);
    }

    #[cfg(feature = "board-pixel4")]
    #[test]
    fn pixel4_layout() {
        let (l1, l2) = tables();
        let w = |va, el, a| walk(&l1, &l2, RAM_START + 0x10_0000, va, el, a);
        // The bootloader's framebuffer: device memory, kernel only.
        let fb = 0x9c40_0000;
        assert_eq!(w(fb, El::El1, Access::Write), Walk::Allowed { pa: fb, device: true });
        assert_eq!(w(fb, El::El0, Access::Read), Walk::Fault);
        assert_eq!(w(fb, El::El1, Access::Execute), Walk::Fault);
        // The GIC distributor, below 1 GiB.
        assert_eq!(w(0x17a0_0000, El::El1, Access::Write), Walk::Allowed { pa: 0x17a0_0000, device: true });
        // The second GiB holds nothing gen uses.
        assert_eq!(w(0x4000_0000, El::El1, Access::Read), Walk::Fault);
        assert_eq!(w(RAM_START, El::El1, Access::Execute), Walk::Allowed { pa: RAM_START, device: false });
    }

    #[cfg(feature = "board-pixel8")]
    #[test]
    fn pixel8_layout() {
        let (l1, l2) = tables();
        let w = |va, el, a| walk(&l1, &l2, RAM_START + 0x10_0000, va, el, a);
        // The bootloader's splash framebuffer, in the fourth GiB.
        let fb = 0xfac0_0000;
        assert_eq!(w(fb, El::El1, Access::Write), Walk::Allowed { pa: fb, device: true });
        assert_eq!(w(fb, El::El0, Access::Read), Walk::Fault);
        assert_eq!(w(fb, El::El1, Access::Execute), Walk::Fault);
        // GIC, watchdog and display controller, below 1 GiB.
        for reg in [0x1040_0000, 0x1006_0000, 0x1947_0030] {
            assert_eq!(w(reg, El::El1, Access::Write), Walk::Allowed { pa: reg, device: true });
        }
        // Firmware-reserved RAM between gen's GiBs is not mapped at all.
        assert_eq!(w(0x8000_0000, El::El1, Access::Read), Walk::Fault);
        assert_eq!(w(0x8_8000_0000, El::El1, Access::Read), Walk::Fault);
        // gen runs above 4 GiB.
        assert_eq!(w(RAM_START, El::El1, Access::Execute), Walk::Allowed { pa: RAM_START, device: false });
    }

    /// `Policy` keeps one `Entry` per package and changes only the package
    /// an event names (the harnesses in permission.rs check `Entry`).
    #[test]
    fn policy_changes_only_the_named_package() {
        use crate::permission::*;
        let pkgs = ["a", "b", "c"];
        let snapshot = |p: &Policy<&str>| pkgs.map(|x| p.entry(&x));
        let mut policy: Policy<&str> = Policy::new();
        // Every sequence of three events over three packages.
        let events: Vec<(usize, u8)> = (0..3).flat_map(|p| (0..5).map(move |e| (p, e))).collect();
        for a in &events {
            for b in &events {
                for c in &events {
                    policy = Policy::new();
                    for &(p, e) in [a, b, c] {
                        let before = snapshot(&policy);
                        let name = pkgs[p];
                        match e {
                            0 => policy.record(answer(SYSTEM_SURFACE, ALLOW, name).unwrap()),
                            1 => policy.record(answer(SYSTEM_SURFACE, ALLOW_ONCE, name).unwrap()),
                            2 => policy.record(answer(SYSTEM_SURFACE, DENY, name).unwrap()),
                            3 => policy.revoke(&name),
                            _ => policy.end_request(),
                        }
                        let after = snapshot(&policy);
                        for i in 0..3 {
                            let expected = match e {
                                0 if i == p => before[i].answered(Choice::Allow),
                                1 if i == p => before[i].answered(Choice::AllowOnce),
                                2 if i == p => before[i].answered(Choice::Deny),
                                3 if i == p => before[i].revoked(),
                                4 => before[i].request_ended(),
                                _ => before[i],
                            };
                            assert_eq!(after[i], expected, "event {e} on {name}");
                        }
                    }
                    let saved = Policy::restore(policy.with(Entry::Allowed), policy.with(Entry::Denied));
                    for x in pkgs {
                        let kept = match policy.entry(&x) { Entry::Once => Entry::Unset, e => e };
                        assert_eq!(saved.entry(&x), kept);
                    }
                }
            }
        }
        let _ = policy;
    }
}
