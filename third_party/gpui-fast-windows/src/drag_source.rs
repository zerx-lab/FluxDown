// Outbound native file drag: an internal GPUI drag that leaves the window is handed to the
// Windows shell as a regular file drag (Explorer, desktop, other apps).
#![deny(unsafe_op_in_unsafe_fn)]

use std::{cell::RefCell, os::windows::ffi::OsStrExt as _, path::Path};

use anyhow::{Context as _, Result, anyhow};
use gpui::ExternalDragPayload;
use gpui_util::ResultExt;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        System::{
            Com::{IBindCtx, IDataObject},
            Ole::{DROPEFFECT_COPY, DROPEFFECT_MOVE, IDropSource},
        },
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, VK_LBUTTON, VK_RBUTTON},
            Shell::{
                BHID_DataObject, Common::ITEMIDLIST, ILCreateFromPathW, ILFree, IShellItemArray,
                SHCreateShellItemArrayFromIDLists, SHDoDragDrop,
            },
            WindowsAndMessaging::{GetSystemMetrics, PostMessageW, SM_SWAPBUTTON},
        },
    },
    core::PCWSTR,
};

use crate::events::WM_GPUI_START_EXTERNAL_DRAG;

/// Data object prepared by `start_external_drag`, consumed once the input callback has
/// returned. The shell drag loop is modal and pumps this window's messages, so it must not
/// run inside the input dispatch that requested it.
#[derive(Default)]
pub(crate) struct PendingExternalDrag(RefCell<Option<IDataObject>>);

impl PendingExternalDrag {
    pub(crate) fn take(&self) -> Option<IDataObject> {
        self.0.borrow_mut().take()
    }
}

/// Prepares the shell data object for `payload` and queues the drag loop on `hwnd`.
pub(crate) fn schedule(
    hwnd: HWND,
    validation_number: usize,
    pending: &PendingExternalDrag,
    payload: &ExternalDragPayload,
) -> bool {
    let Some(data) = data_object(payload)
        .context("failed to prepare native file drag")
        .log_err()
    else {
        return false;
    };
    pending.0.replace(Some(data));
    // SAFETY: Posting to this UI thread's own window; no pointers are passed.
    let posted = unsafe {
        PostMessageW(
            Some(hwnd),
            WM_GPUI_START_EXTERNAL_DRAG,
            WPARAM(validation_number),
            LPARAM(0),
        )
    };
    if posted
        .context("failed to queue native file drag")
        .log_err()
        .is_none()
    {
        pending.take();
        return false;
    }
    true
}

/// Runs the modal shell drag loop. Returns once the drop completed or was cancelled.
pub(crate) fn run(hwnd: HWND, data: &IDataObject) {
    // The button may have been released before the queued message ran. Starting the loop
    // then would drop at the current cursor position without any user gesture.
    if !primary_button_down() {
        return;
    }
    // GPUI captures the mouse on button down; the drag loop owns the pointer from here on.
    // SAFETY: Called on the UI thread that owns the capture.
    unsafe { ReleaseCapture() }
        .context("failed to release mouse capture before native file drag")
        .log_err();
    // SAFETY: `data` is a live shell data object; passing no drop source makes the shell
    // supply its default one (cursor feedback, drag image, Escape to cancel).
    let result = unsafe {
        SHDoDragDrop(
            Some(hwnd),
            data,
            None::<&IDropSource>,
            DROPEFFECT_COPY | DROPEFFECT_MOVE,
        )
    };
    match result {
        Ok(effect) => log::debug!("native file drag finished: effect={}", effect.0),
        Err(error) => log::warn!("native file drag failed: {error}"),
    }
}

fn primary_button_down() -> bool {
    // SAFETY: Plain system metric query.
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    let button = if swapped { VK_RBUTTON } else { VK_LBUTTON };
    // SAFETY: Plain key state query; the high bit reports the physical button as down.
    let state = unsafe { GetAsyncKeyState(i32::from(button.0)) };
    state < 0
}

/// Absolute shell item ID list, freed on drop.
struct IdList(*mut ITEMIDLIST);

impl Drop for IdList {
    fn drop(&mut self) {
        // SAFETY: Allocated by `ILCreateFromPathW` and owned exclusively by this value.
        unsafe { ILFree(Some(self.0.cast_const())) };
    }
}

fn id_list(path: &Path) -> Result<IdList> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(anyhow!("path contains a nul character: {}", path.display()));
    }
    wide.push(0);
    // SAFETY: `wide` is a nul-terminated UTF-16 string that outlives the call.
    let list = unsafe { ILCreateFromPathW(PCWSTR(wide.as_ptr())) };
    if list.is_null() {
        return Err(anyhow!("no shell item for {}", path.display()));
    }
    Ok(IdList(list))
}

/// Builds the shell's own data object for the paths, which carries `CF_HDROP`, shell ID
/// lists and drag image support, and lets targets perform an optimized move.
fn data_object(payload: &ExternalDragPayload) -> Result<IDataObject> {
    let ExternalDragPayload::Files(paths) = payload;
    if paths.entries().is_empty() {
        return Err(anyhow!("no paths to drag"));
    }
    let lists = paths
        .entries()
        .iter()
        .map(|(path, _)| id_list(path))
        .collect::<Result<Vec<_>>>()?;
    let raw: Vec<*const ITEMIDLIST> = lists.iter().map(|list| list.0.cast_const()).collect();
    // SAFETY: Every pointer in `raw` is a valid absolute ID list kept alive by `lists`;
    // the shell item array copies them.
    let items: IShellItemArray = unsafe { SHCreateShellItemArrayFromIDLists(&raw) }?;
    // SAFETY: `items` is a live shell item array; no bind context is required.
    Ok(unsafe { items.BindToHandler(None::<&IBindCtx>, &BHID_DataObject) }?)
}
