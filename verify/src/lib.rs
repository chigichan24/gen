//! Host build of the kernel's pure isolation rules, for Kani and tests.
//! The source is the kernel's own file, not a copy.

#[path = "../../kernel/src/isolation.rs"]
pub mod isolation;

#[path = "../../kernel/src/stage2.rs"]
pub mod stage2;

extern crate alloc;

#[path = "../../kernel/src/permission.rs"]
pub mod permission;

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
