//! Host build of the kernel's pure isolation rules, for Kani and tests.
//! The source is the kernel's own file, not a copy.

#[path = "../../kernel/src/isolation.rs"]
pub mod isolation;

#[path = "../../kernel/src/stage2.rs"]
pub mod stage2;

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
}
