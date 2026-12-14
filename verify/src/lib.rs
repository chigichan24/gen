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
        build_tables(&mut l1, &mut l2, 0x4010_0000);
        (l1, l2)
    }

    #[test]
    fn spot_checks() {
        let (l1, l2) = tables();
        let w = |va, el, a| walk(&l1, &l2, 0x4010_0000, va, el, a);
        assert_eq!(w(USER_WINDOW, El::El0, Access::Execute), Walk::Allowed { pa: USER_WINDOW, device: false });
        assert_eq!(w(USER_WINDOW - 1, El::El0, Access::Read), Walk::Fault);
        assert_eq!(w(0x0900_0000, El::El0, Access::Read), Walk::Fault); // UART
        assert_eq!(w(0x0900_0000, El::El1, Access::Write), Walk::Allowed { pa: 0x0900_0000, device: true });
        assert_eq!(w(USER_WINDOW, El::El1, Access::Execute), Walk::Fault);
        assert!(!user_range_ok(u64::MAX, 2));
        assert!(user_range_ok(USER_WINDOW_END - 1, 1));
        assert!(!user_range_ok(USER_WINDOW_END - 1, 2));
    }
}
