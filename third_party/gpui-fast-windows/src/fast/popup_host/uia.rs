// Modified by Longbridge for gpui-fast.
//! The UI Automation provider of a popup's windows.
//!
//! What a popup draws is in the GPUI window's accessibility tree, as nodes
//! whose screen rectangles reach past the window's edges. A popup's windows
//! have nothing of their own to show, so both answer `WM_GETOBJECT` with a
//! provider that is neither a control nor a content element: the windows,
//! empty, are left out of the control and content views, where they would
//! otherwise show as empty panes. It has no children, as what the popup
//! draws is already under the window, and showing it under the popup too
//! would give each node two parents.
//!
//! Its input window is what UI Automation finds at a point over what can be
//! hit in the popup, and only there (see [`super::panel`]). A point query
//! there ends at that window, not at what the popup draws: the provider of
//! the GPUI window's tree, which could answer it, is private to
//! `accesskit_windows`.
//!
//! The provider is free-threaded: UI Automation may call it on any thread.
//! It holds only its window's handle.

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::Variant::VARIANT,
        UI::{
            Accessibility::{
                IRawElementProviderSimple, IRawElementProviderSimple_Impl, ProviderOptions,
                ProviderOptions_ServerSideProvider, UIA_IsContentElementPropertyId,
                UIA_IsControlElementPropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID,
                UiaHostProviderFromHwnd, UiaReturnRawElementProvider, UiaRootObjectId,
            },
            WindowsAndMessaging::OBJID_CLIENT,
        },
    },
    core::{Error, IUnknown, Result, implement},
};

/// Answers `WM_GETOBJECT` for popup window `hwnd`. `None` for an object
/// that is not the popup's client area, which `DefWindowProc` answers.
pub(super) fn answer(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    // The object ID is 32 bits wide, whatever the width of `lparam`.
    let object = lparam.0 as i32;
    if object < 0 && object != UiaRootObjectId && object != OBJID_CLIENT.0 {
        return None;
    }
    let provider: IRawElementProviderSimple = Popup {
        hwnd: hwnd.0 as isize,
    }
    .into();
    Some(unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &provider) })
}

#[implement(IRawElementProviderSimple)]
struct Popup {
    /// The handle of the popup's window it answers for.
    hwnd: isize,
}

#[allow(non_snake_case)]
impl IRawElementProviderSimple_Impl for Popup_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, _: UIA_PATTERN_ID) -> Result<IUnknown> {
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        if property == UIA_IsControlElementPropertyId || property == UIA_IsContentElementPropertyId
        {
            return Ok(false.into());
        }
        // The rest is the popup window's, as UI Automation sees it.
        Ok(VARIANT::default())
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        unsafe { UiaHostProviderFromHwnd(HWND(self.hwnd as *mut _)) }
    }
}
