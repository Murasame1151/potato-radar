use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FileOpenDialog, FileSaveDialog, IFileDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH};
use windows::core::{HSTRING, PCWSTR, w};

/// The window the user is working in, to be the dialog's owner; asked for on the window's thread.
pub(super) fn owner() -> isize {
    // SAFETY: takes nothing, answers null when no window of this thread is active
    unsafe { GetActiveWindow().0 as isize }
}

/// `海猴通鉴-备份-20261213.zip`, by the machine's local date.
fn default_name() -> HSTRING {
    // SAFETY: takes nothing
    let t = unsafe { GetLocalTime() };
    HSTRING::from(&*crate::lang::t(&format!("海猴通鉴-备份-{:04}{:02}{:02}.zip", t.wYear, t.wMonth, t.wDay)))
}

/// The zip the user picks: one to read (`open`) or one to write, which the dialog has asked about if it is there
/// already. None when he cancels. Blocks until then, so it is called on a thread of its own: the window's thread
/// drops what reaches it while it is inside a call (kit's `tell`), and would stand still behind the dialog.
pub(super) fn pick(open: bool, owner: isize) -> Option<PathBuf> {
    show(open, owner, None)
}

/// A replay to open, for 录像回放, starting in the game's replay folder when there is one. Blocks as `pick` does.
pub(super) fn pick_replay(owner: isize, folder: Option<PathBuf>) -> Option<PathBuf> {
    show(true, owner, Some(folder))
}

/// `replays`: Some for a replay to open (in that folder), None for the backup zip.
fn show(open: bool, owner: isize, replays: Option<Option<PathBuf>>) -> Option<PathBuf> {
    // SAFETY: COM is set up for this thread before the calls and taken down after them; every string handed over
    // outlives its call; the path COM allocates is freed once copied.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().ok()?;
        let picked = (|| {
            let dialog: IFileDialog = CoCreateInstance(if open { &FileOpenDialog } else { &FileSaveDialog }, None, CLSCTX_INPROC_SERVER).ok()?;
            // in the language of the thread, which the caller set
            let kind = HSTRING::from(&*crate::lang::t(if replays.is_some() { "对局录像 (*.wowsreplay)" } else { "海猴通鉴备份 (*.zip)" }));
            let kind = PCWSTR(kind.as_ptr());
            if let Some(folder) = &replays {
                dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: kind, pszSpec: w!("*.wowsreplay") }]).ok()?;
                // a folder that cannot be opened leaves the dialog where it would have been
                if let Some(item) = folder.as_ref().and_then(|f| SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(f.as_os_str()), None).ok()) {
                    let _ = dialog.SetFolder(&item);
                }
            } else {
                dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: kind, pszSpec: w!("*.zip") }]).ok()?;
                dialog.SetDefaultExtension(w!("zip")).ok()?;
            }
            if !open {
                dialog.SetFileName(&default_name()).ok()?;
            }
            dialog.Show(Some(HWND(owner as _))).ok()?; // an error here is the user's Cancel
            let path = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let text = path.to_string().ok();
            CoTaskMemFree(Some(path.0 as _));
            text.map(PathBuf::from)
        })();
        CoUninitialize();
        picked
    }
}
