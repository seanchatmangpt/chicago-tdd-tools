// compile-flags: --crate-type lib
#![allow(dead_code)]

#[cfg(test)]
mod tests {
    fn add(a: i32, b: i32) -> i32 { a + b }

    #[test]
    fn missing_message() {
        assert_eq!(add(1, 2), 3);
        assert_ne!(add(1, 2), 0);
        assert!(add(1, 2) > 0);
    }

    #[test]
    fn trailing_comma_is_not_a_message() {
        assert!(add(1, 2) > 0,);
        assert_eq!(add(1, 2), 3,);
    }

    #[test]
    fn debug_asserts_missing_message() {
        debug_assert!(add(1, 2) > 0);
        debug_assert_eq!(add(1, 2), 3);
        debug_assert_ne!(add(1, 2), 0);
    }

    #[test]
    fn debug_asserts_with_message_ok() {
        debug_assert!(add(1, 2) > 0, "positive");
        debug_assert_eq!(add(1, 2), 3, "sum");
        assert!(add(1, 2) > 0, "message with trailing comma",);
    }

    #[test]
    fn has_message_ok() {
        assert_eq!(add(1, 2), 3, "1+2 should be 3");
        assert_ne!(add(1, 2), 0, "result should not be zero");
        assert!(add(1, 2) > 0, "result should be positive");
    }
}

// `cfg(not(test))` is production code: bare asserts here must NOT warn.
#[cfg(not(test))]
mod prod {
    #[test]
    fn not_test_cfg_but_has_attr() {}

    pub fn check(x: i32) {
        assert!(x > 0);
    }
}
