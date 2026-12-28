//! The system can end the program without a window being closed: `AppleScript`, Dock > Quit, logging out. The windowing
//! library does not let anybody refuse that, so the question is added to its application delegate here. This is the
//! only place with unsafe code.
#![cfg_attr(
    target_os = "macos",
    allow(
        unsafe_code,
        reason = "adds one method to a class of the system, which has no safe interface"
    )
)]
#![cfg_attr(not(target_os = "macos"), forbid(unsafe_code))]

/// Makes the system ask `stay` before it ends the program. When it says `true`, the program stays. `false` when the
/// system could not be made to ask, so that the program can say so.
#[cfg(target_os = "macos")]
pub fn install(stay: fn() -> bool) -> bool {
    mac::install(stay)
}

#[cfg(not(target_os = "macos"))]
pub fn install(_: fn() -> bool) -> bool {
    true
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::ffi::class_addMethod;
    use objc2::runtime::{AnyClass, AnyObject, Sel};
    use objc2::sel;
    use std::sync::OnceLock;

    static STAY: OnceLock<fn() -> bool> = OnceLock::new();

    const CANCEL: usize = 0;
    const NOW: usize = 1;

    type Reply = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize;

    extern "C-unwind" fn should_terminate(_: *mut AnyObject, _: Sel, _: *mut AnyObject) -> usize {
        match STAY.get() {
            Some(stay) if stay() => CANCEL,
            _ => NOW,
        }
    }

    pub(super) fn install(stay: fn() -> bool) -> bool {
        let _ = STAY.set(stay);
        let Some(class) = AnyClass::get(c"TaoAppDelegateParent") else {
            return false;
        };
        // SAFETY: the function has the signature that the encoding `Q@:@` and the selector say, and a class lives
        // for as long as the program runs.
        unsafe {
            let method =
                std::mem::transmute::<Reply, unsafe extern "C-unwind" fn()>(should_terminate);
            class_addMethod(
                std::ptr::from_ref(class).cast_mut(),
                sel!(applicationShouldTerminate:),
                method,
                c"Q@:@".as_ptr(),
            )
            .as_bool()
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn says_so_when_the_class_is_not_there() {
        assert!(!super::install(|| false));
    }
}
