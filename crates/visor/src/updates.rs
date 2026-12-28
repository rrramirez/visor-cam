//! App updates through Sparkle on macOS.
//!
//! The packaged app carries `Sparkle.framework` and the feed URL and public
//! key in its Info.plist; Sparkle asks the user once whether to check
//! automatically and verifies every update's signature before installing it.
//! Development builds and other platforms have no updater.
//!
//! Release candidates are in the same feed, in a channel of their own that
//! Sparkle only looks in when the updater's delegate names it.

/// The feed's channels to look in besides the default one, which has the
/// stable versions. `scripts/release-macos.sh` publishes to them.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn channels(release_candidates: bool) -> &'static [&'static str] {
    if release_candidates { &["rc"] } else { &[] }
}

/// Whether Sparkle may go online for a check of this kind
/// (`SPUUpdateCheck`). It has ways to check in the background without automatic
/// checks being on, such as a change of channels; Visor doesn't.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn may_check(check: isize, automatic: bool) -> bool {
    const IN_BACKGROUND: isize = 1;
    check != IN_BACKGROUND || automatic
}

pub struct Updater {
    #[cfg(target_os = "macos")]
    controller: objc2::rc::Retained<objc2::runtime::AnyObject>,
    /// Sparkle only holds it weakly.
    #[cfg(target_os = "macos")]
    delegate: objc2::rc::Retained<macos::Delegate>,
}

impl Updater {
    /// Starts Sparkle's updater if Visor is running from its app bundle with
    /// Sparkle inside. Must run on the main thread.
    ///
    /// `release_candidates` says whether updates include them, and is only
    /// asked if there is an updater. Sparkle has to know before it starts: it
    /// takes a change after that as a reason to check at once, even for those
    /// who said no to automatic checks.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub fn start(release_candidates: impl FnOnce() -> bool) -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            let (controller, delegate) = macos::start(release_candidates)?;
            tracing::info!("updates: Sparkle started");
            Some(Self {
                controller,
                delegate,
            })
        }
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// Whether updates include release candidates, from the next check on.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub fn set_release_candidates(&self, on: bool) {
        #[cfg(target_os = "macos")]
        if self.delegate.set_release_candidates(on) {
            macos::reset_cycle(&self.controller);
        }
    }

    /// Checks for an update now and shows the result.
    pub fn check_now(&self) {
        #[cfg(target_os = "macos")]
        macos::check_now(&self.controller);
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::Cell;

    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject};
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_foundation::{NSBundle, NSError, NSSet, NSString};

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and Delegate
        // doesn't implement Drop.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "VisorUpdaterDelegate"]
        #[ivars = Cell<bool>]
        /// The part of Sparkle's `SPUUpdaterDelegate` Visor needs. All its
        /// methods are optional, and called on the main thread.
        pub struct Delegate;

        impl Delegate {
            // SAFETY: the signature SPUUpdaterDelegate.h declares.
            #[unsafe(method_id(allowedChannelsForUpdater:))]
            fn allowed_channels(&self, _updater: &AnyObject) -> Retained<NSSet<NSString>> {
                let names: Vec<_> = super::channels(self.ivars().get())
                    .iter()
                    .map(|name| NSString::from_str(name))
                    .collect();
                NSSet::from_retained_slice(&names)
            }

            // SAFETY: as above; the check is an SPUUpdateCheck (NSInteger),
            // the error an NSError ** to fill in when refusing.
            #[unsafe(method(updater:mayPerformUpdateCheck:error:))]
            fn may_check(
                &self,
                updater: &AnyObject,
                check: isize,
                error: *mut *mut NSError,
            ) -> Bool {
                // SAFETY: a BOOL property of SPUUpdater, on the main thread.
                let automatic: bool = unsafe { msg_send![updater, automaticallyChecksForUpdates] };
                let may = super::may_check(check, automatic);
                if !may && !error.is_null() {
                    // SAFETY: a code and domain are all an NSError needs. The
                    // caller takes it autoreleased, as Cocoa's errors are.
                    unsafe {
                        let refused = NSError::errorWithDomain_code_userInfo(
                            &NSString::from_str("com.rrramirez.visor.updates"),
                            1,
                            None,
                        );
                        *error = Retained::autorelease_ptr(refused);
                    }
                }
                Bool::new(may)
            }

            // SAFETY: as above; the item is an SUAppcastItem.
            #[unsafe(method(updater:didFindValidUpdate:))]
            fn found_update(&self, _updater: &AnyObject, item: &AnyObject) {
                // SAFETY: a nonnull NSString property of SUAppcastItem.
                let version: Retained<NSString> = unsafe { msg_send![item, displayVersionString] };
                tracing::info!(%version, "updates: found one");
            }
        }
    );

    impl Delegate {
        fn new(mtm: MainThreadMarker, release_candidates: bool) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(Cell::new(release_candidates));
            // SAFETY: NSObject's init.
            unsafe { msg_send![super(this), init] }
        }

        /// True if that's a change.
        pub fn set_release_candidates(&self, on: bool) -> bool {
            self.ivars().replace(on) != on
        }
    }

    pub fn start(
        release_candidates: impl FnOnce() -> bool,
    ) -> Option<(Retained<AnyObject>, Retained<Delegate>)> {
        let mtm = MainThreadMarker::new()?;
        let app = NSBundle::mainBundle().bundlePath().to_string();
        if !app.ends_with(".app") {
            return None;
        }
        let framework = format!("{app}/Contents/Frameworks/Sparkle.framework");
        let bundle = NSBundle::bundleWithPath(&NSString::from_str(&framework))?;
        // SAFETY: loads the Sparkle framework shipped (and signed) inside
        // Visor's own bundle; its initializers have no preconditions.
        if !unsafe { bundle.load() } {
            tracing::warn!("updates: could not load {framework}");
            return None;
        }
        let class = AnyClass::get(c"SPUStandardUpdaterController")?;
        let delegate = Delegate::new(mtm, release_candidates());
        // SAFETY: Sparkle's documented initializer; a nil delegate uses the
        // standard behaviour. Called on the main thread (checked above).
        let controller: Option<Retained<AnyObject>> = unsafe {
            let allocated: Allocated<AnyObject> = msg_send![class, alloc];
            msg_send![
                allocated,
                initWithStartingUpdater: Bool::YES,
                updaterDelegate: &*delegate,
                userDriverDelegate: Option::<&AnyObject>::None
            ]
        };
        Some((controller?, delegate))
    }

    /// Has Sparkle plan its automatic checks again after a change to what it
    /// looks for, which makes it check soon. Not for those who said no to
    /// automatic checks, or haven't been asked: Sparkle would check anyway.
    pub fn reset_cycle(controller: &AnyObject) {
        // SAFETY: the controller's updater, and its documented method for this,
        // on the main thread.
        unsafe {
            let updater: Retained<AnyObject> = msg_send![controller, updater];
            let automatic: bool = msg_send![&updater, automaticallyChecksForUpdates];
            if automatic {
                let _: () = msg_send![&updater, resetUpdateCycleAfterShortDelay];
            }
        }
    }

    pub fn check_now(controller: &AnyObject) {
        // SAFETY: an action method taking an optional sender, on the main thread.
        unsafe {
            let _: () = msg_send![controller, checkForUpdates: Option::<&AnyObject>::None];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{channels, may_check};

    #[test]
    fn visor_only_goes_online_in_the_background_with_a_yes() {
        let (by_the_user, in_the_background) = (0, 1);
        assert!(!may_check(in_the_background, false));
        assert!(may_check(in_the_background, true));
        assert!(may_check(by_the_user, false));
    }

    #[test]
    fn only_those_who_opted_in_look_for_release_candidates() {
        assert!(channels(false).is_empty());
        // The channel scripts/release-macos.sh publishes them to.
        assert_eq!(channels(true), ["rc"]);
    }
}
