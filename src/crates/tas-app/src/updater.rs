//! Updates through Sparkle. Only the Developer ID build has `Contents/Frameworks/Sparkle.framework`;
//! without it (`cargo run`, tests, the App Store build) nothing starts and there is no menu item.

#![allow(unsafe_code)]

#[cfg(target_os = "macos")]
mod imp {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::{NSBundle, NSString};
    use std::cell::OnceCell;

    thread_local! {
        /// The `SPUStandardUpdaterController`. It lives on the main thread until the app exits.
        static UPDATER: OnceCell<Option<Retained<AnyObject>>> = const { OnceCell::new() };
    }

    fn controller() -> Option<Retained<AnyObject>> {
        let frameworks = NSBundle::mainBundle().privateFrameworksPath()?;
        let path = NSString::from_str(&format!("{frameworks}/Sparkle.framework"));
        // SAFETY: loading runs the framework's initializers; Sparkle 2.9.0 is pinned and signed with the app.
        if !unsafe { NSBundle::bundleWithPath(&path)?.load() } {
            return None;
        }
        let class = AnyClass::get(c"SPUStandardUpdaterController")?;
        let none: *mut AnyObject = std::ptr::null_mut();
        // SAFETY: the selector and argument types match Sparkle 2's public
        // `-initWithStartingUpdater:updaterDelegate:userDriverDelegate:`; delegates may be nil.
        unsafe {
            let obj: objc2::rc::Allocated<AnyObject> = msg_send![class, alloc];
            msg_send![obj, initWithStartingUpdater: Bool::YES, updaterDelegate: none, userDriverDelegate: none]
        }
    }

    /// Starts Sparkle's scheduled checks. Returns `false` if this build has no Sparkle.
    pub fn start() -> bool {
        UPDATER.with(|cell| cell.get_or_init(controller).is_some())
    }

    /// Shows Sparkle's "Check for Updates" window.
    pub fn check() {
        UPDATER.with(|cell| {
            if let Some(Some(updater)) = cell.get() {
                let none: *mut AnyObject = std::ptr::null_mut();
                // SAFETY: `checkForUpdates:` is a public IBAction of the controller; the sender may be nil.
                let () = unsafe { msg_send![updater, checkForUpdates: none] };
            }
        });
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn start() -> bool {
        false
    }
    pub fn check() {}
}

pub use imp::{check, start};

#[cfg(test)]
mod tests {
    #[test]
    fn a_build_without_sparkle_starts_nothing() {
        assert!(!super::start());
        super::check(); // must not crash
    }
}
