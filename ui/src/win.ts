// Desktop window control for radar-app (Tauri). Every call is a no-op in a plain browser (npm run dev).
// Permissions: crates/radar-app/capabilities/default.json.
import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow, LogicalSize } from "@tauri-apps/api/window";

export const inApp = isTauri();
const FULL = { w: 840, h: 440 }; // default size, as in tauri.conf.json
const FULL_MIN = { w: 720, h: 400 }; // matches tauri.conf.json minWidth / minHeight
const PAD = 38; // main's vertical padding (styles.css)
const MINI = { w: 260, h: 116 };

/** Current inner size in CSS (logical) pixels. */
async function size() {
  const w = getCurrentWindow();
  const [s, k] = await Promise.all([w.innerSize(), w.scaleFactor()]);
  return { w: s.width / k, h: s.height / k };
}

const resize = (w: number, h: number) => getCurrentWindow().setSize(new LogicalSize(Math.round(w), Math.round(h)));

// One window change at a time: each reads the current size, so overlapping ones would undo each other.
let queue: Promise<void> = Promise.resolve();
const inTurn = (f: () => Promise<void>) => { if (inApp) queue = queue.then(f).catch(console.error); };

/** Make the window as tall as the right pane needs, within the default height and the screen; its width stays. */
export const fitHeight = (pane: number) => inTurn(async () => {
  const s = await size();
  await resize(s.w, Math.max(FULL.h, Math.min(pane + PAD, screen.availHeight - 40)));
});

/** Enter or leave the mini panel: a small always-on-top window, restored to the full size it came from.
 * `remember` is false when re-applying mini at startup: the window then has its default size, not the user's. */
export const setMini = (on: boolean, remember = true) => inTurn(async () => {
  const w = getCurrentWindow();
  if (on) {
    const s = await size();
    if (remember) localStorage.setItem("winSize", JSON.stringify(s));
    // no title bar: on a transparent window it would stay an opaque strip; the panel itself is the drag handle
    await w.setDecorations(false);
    await w.setShadow(false);
    await w.setMinSize(new LogicalSize(MINI.w - 60, MINI.h - 40));
    await resize(MINI.w, MINI.h);
    await w.setAlwaysOnTop(true);
  } else {
    const s = JSON.parse(localStorage.getItem("winSize") ?? "null") ?? FULL;
    await w.setAlwaysOnTop(false);
    await w.setDecorations(true);
    await w.setShadow(true);
    await w.setMinSize(new LogicalSize(FULL_MIN.w, FULL_MIN.h));
    await resize(s.w, s.h);
  }
});

/** Move the window with the mouse (the mini panel has no title bar). */
export const drag = () => { if (inApp) getCurrentWindow().startDragging(); };
