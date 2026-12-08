use gpui_kit::*;

use crate::model::Model;

pub struct Resident {
    pub model: Entity<Model>,
}

impl Global for Resident {}

pub fn keep(model: &Entity<Model>, cx: &mut App) {
    cx.set_global(Resident { model: model.clone() });
    platform::stay_awake();
}

pub fn model(cx: &App) -> Option<Entity<Model>> {
    cx.try_global::<Resident>().map(|r| r.model.clone())
}

/// Hands freed heap pages back to the system. The allocator keeps pages it has freed
/// for reuse, so after a burst (launch, browsing, closing the window) the footprint
/// stays at its high-water mark; this returns the pages nothing uses any more.
pub fn trim_heap() {
    platform::trim_heap();
}

pub fn open_at_login() -> bool {
    platform::login_enabled()
}

pub fn set_open_at_login(on: bool) -> Result<(), String> {
    platform::set_login(on)
}

#[cfg(target_os = "macos")]
mod platform {
    use std::sync::OnceLock;

    use objc2::rc::Retained;
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
    use objc2_service_management::{SMAppService, SMAppServiceStatus};

    struct Token(#[allow(dead_code)] Retained<ProtocolObject<dyn NSObjectProtocol>>);
    unsafe impl Send for Token {}
    unsafe impl Sync for Token {}

    static ACTIVITY: OnceLock<Token> = OnceLock::new();

    pub fn stay_awake() {
        ACTIVITY.get_or_init(|| {
            let reason = NSString::from_str("Syncing messages and drafting replies");
            Token(NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::UserInitiatedAllowingIdleSystemSleep, &reason))
        });
    }

    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }

    pub fn trim_heap() {
        // A null zone means every zone; a goal of 0 means release all it can.
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    }

    pub fn login_enabled() -> bool {
        unsafe { SMAppService::mainAppService().status() == SMAppServiceStatus::Enabled }
    }

    pub fn set_login(on: bool) -> Result<(), String> {
        let service = unsafe { SMAppService::mainAppService() };
        let result = if on { unsafe { service.registerAndReturnError() } } else { unsafe { service.unregisterAndReturnError() } };
        result.map_err(|e| e.localizedDescription().to_string())
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    pub fn stay_awake() {}

    pub fn trim_heap() {}

    pub fn login_enabled() -> bool {
        false
    }

    pub fn set_login(_: bool) -> Result<(), String> {
        Err("Open at login is only available on macOS.".into())
    }
}
