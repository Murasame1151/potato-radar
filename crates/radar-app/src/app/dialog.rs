//! picked in 游戏目录. The kit has none.
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

/// Hands a URL to the default browser via `ShellExecuteW` on a detached thread so the UI thread never blocks and no
/// console window flashes (`explorer.exe <url>` splits unquoted `=` in query strings and falls back to Documents).
pub(super) fn open_url(url: impl Into<String>) {
    let url = url.into();
    if let Some(file) = std::env::var_os("RADAR_E2E_OPENED") {
        let _ = std::fs::write(file, &url);
        return;
    }
    let _ = std::thread::Builder::new().name("open-url".into()).spawn(move || {
        // SAFETY: STA COM is initialized for this thread (and torn down if initialization succeeded), and `target`
        // outlives the `ShellExecuteW` call.
        unsafe {
            let co = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let target = HSTRING::from(&url);
            let _ = ShellExecuteW(None, w!("open"), &target, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
            if co.is_ok() {
                CoUninitialize();
            }
        }
    });
}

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
    show(open, owner, Kind::Zip)
}

/// A replay to open, for 录像回放, starting in the game's replay folder when there is one. Blocks as `pick` does.
pub(super) fn pick_replay(owner: isize, folder: Option<PathBuf>) -> Option<PathBuf> {
    show(true, owner, Kind::Replay(folder))
}

/// A game folder, for 游戏目录, starting in `folder` when there is one. Blocks as `pick` does.
pub(super) fn pick_folder(owner: isize, folder: Option<PathBuf>) -> Option<PathBuf> {
    show(true, owner, Kind::Folder(folder))
}

/// An ApeRadar `WatchList.json` file to import into 小本本 (read-only). Blocks as `pick` does.
pub(super) fn pick_watchlist(owner: isize) -> Option<PathBuf> {
    show(true, owner, Kind::WatchList)
}

/// What is picked: the backup zip, a replay, a folder, or an ApeRadar WatchList.json.
enum Kind {
    Zip,
    Replay(Option<PathBuf>),
    Folder(Option<PathBuf>),
    WatchList,
}

fn show(open: bool, owner: isize, what: Kind) -> Option<PathBuf> {
    // SAFETY: COM is set up for this thread before the calls and taken down after them; every string handed over
    // outlives its call; the path COM allocates is freed once copied.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().ok()?;
        let picked = (|| {
            let dialog: IFileDialog = CoCreateInstance(if open { &FileOpenDialog } else { &FileSaveDialog }, None, CLSCTX_INPROC_SERVER).ok()?;
            // in the language of the thread, which the caller set
            let kind_label = match what {
                Kind::Zip => "海猴通鉴备份 (*.zip)",
                Kind::WatchList => "ApeRadar 关注名单 (*.json)",
                _ => "对局录像 (*.wowsreplay)",
            };
            let kind = HSTRING::from(&*crate::lang::t(kind_label));
            let kind = PCWSTR(kind.as_ptr());
            match &what {
                Kind::Replay(folder) | Kind::Folder(folder) => {
                    if matches!(what, Kind::Folder(_)) {
                        dialog.SetOptions(dialog.GetOptions().ok()? | FOS_PICKFOLDERS).ok()?;
                    } else {
                        dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: kind, pszSpec: w!("*.wowsreplay;*.korablireplay") }]).ok()?;
                    }
                    // a folder that cannot be opened leaves the dialog where it would have been
                    if let Some(item) = folder.as_ref().and_then(|f| SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(f.as_os_str()), None).ok()) {
                        let _ = dialog.SetFolder(&item);
                    }
                }
                Kind::WatchList => {
                    dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: kind, pszSpec: w!("*.json") }]).ok()?;
                }
                Kind::Zip => {
                    dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: kind, pszSpec: w!("*.zip") }]).ok()?;
                    dialog.SetDefaultExtension(w!("zip")).ok()?;
                }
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
