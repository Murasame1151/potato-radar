import { useEffect, useRef, useState } from "react";
import { now, points, type Point } from "./analysis.ts";
import { Failed, Focus, Mini, Numbers, Roster, Standing, type Prefs } from "./Battle.tsx";
import { fromServer, history, liveSample, sample, SERVER, withZh, type HistoryEntry, type ServerHistory } from "./data.ts";
import { mapName, pct, shipName } from "./format.ts";
import type { BattleView, LiveFrame, PlayerNow } from "./types.ts";
import { drag, fitHeight, inApp, setMini } from "./win.ts";

/** The battle `radar-cli serve` is following and its live frames; null while it has none (or is not running). */
function useServer() {
  const [real, setReal] = useState<{ battle: BattleView; frames: LiveFrame[] } | null>(null);
  useEffect(() => {
    const get = (path: string) => fetch(SERVER + path).then(r => (r.status === 200 ? r.json() : null)).catch(() => null);
    let shown = ""; // date_time of the battle on screen
    let stage = ""; // the battle as it stands: the server replaces /battle as each player's data lands or is refreshed
    const tick = async () => {
      const b: BattleView | null = await get("/battle");
      if (!b) return;
      const json = JSON.stringify(b);
      if (b.date_time !== shown) {
        // a new battle (or the page opened mid-battle): take everything so far, then follow
        const frames: LiveFrame[] = (await get("/frames")) ?? [];
        [shown, stage] = [b.date_time, json];
        setReal({ battle: b, frames });
        return;
      }
      if (json !== stage) {
        stage = json;
        setReal(r => r && { ...r, battle: b });
      }
      const f: LiveFrame | null = await get("/live");
      if (f) setReal(r => (r && r.frames[r.frames.length - 1]?.clock !== f.clock ? { ...r, frames: [...r.frames, f] } : r));
    };
    tick();
    const id = setInterval(tick, 1000);
    return () => clearInterval(id);
  }, []);
  return real;
}

/** One list kept with a past battle, read when it is opened; empty until it is here, or if there is none. */
function usePast<T>(id: string | undefined, what: "curve" | "players"): T[] {
  const [got, setGot] = useState<{ id: string; list: T[] } | null>(null);
  useEffect(() => {
    if (!id) return;
    let wanted = true; // a slow answer must not land on the battle opened after it
    fetch(`${SERVER}/history/${encodeURIComponent(id)}/${what}`).then(r => (r.status === 200 ? r.json() : []))
      .then((list: T[]) => wanted && setGot({ id, list })).catch(() => {});
    return () => { wanted = false; };
  }, [id, what]);
  return got && got.id === id ? got.list : [];
}

type View = "focus" | "roster" | "numbers" | "history" | "settings";
const TABS: [View, string][] = [["focus", "重点"], ["roster", "阵容"], ["numbers", "数据"]];

/** "10.12.2026 06:47:16" → "12-10 06:47" */
const when = (d: string) => `${d.slice(3, 5)}-${d.slice(0, 2)} ${d.slice(11, 16)}`;
const RESULT = { win: ["胜", "us"], loss: ["负", "them"], draw: ["平", ""] };

function History({ open }: { open: (h: HistoryEntry) => void }) {
  // the battles radar-cli serve has logged, with results from the replays; the mock list when it isn't running
  const [real, setReal] = useState<HistoryEntry[] | null>(null);
  useEffect(() => {
    fetch(SERVER + "/history").then(r => (r.status === 200 ? r.json() : null))
      .then((l: ServerHistory[] | null) => setReal(l && l.map(fromServer))).catch(() => setReal(null));
  }, []);
  return (
    <>
      <h2>{real ? "历史" : "历史　样例"}<small>开局预测</small></h2>
      <ul className="card rows past">
        {(real ?? history).map(h => {
          const [text, side] = h.result ? RESULT[h.result] : ["–", ""];
          return (
            <li key={h.id}><button onClick={() => open(h)}>
              <b className={side}>{text}</b><span className="ell">{shipName(h.self)}</span><em className="ell">{mapName(h.battle.map)}</em><em>{when(h.battle.date_time)}</em>
              <strong>{pct(h.battle.win?.margin == null ? null : h.battle.win.margin * 100, 0)}</strong>
            </button></li>
          );
        })}
      </ul>
    </>
  );
}

type AppPrefs = Prefs & { gameDir: string; zhNames: boolean };

function Settings({ prefs, setPrefs }: { prefs: AppPrefs; setPrefs: (p: AppPrefs) => void }) {
  const toggle = (key: "karma" | "yuyuko" | "zhNames", text: string) => (
    <li><label>{text}<input type="checkbox" checked={prefs[key]} onChange={e => setPrefs({ ...prefs, [key]: e.target.checked })} /></label></li>
  );
  return (
    <>
      <h2>设置</h2>
      <ul className="card rows settings">
        <li><label>游戏目录<input value={prefs.gameDir} onChange={e => setPrefs({ ...prefs, gameDir: e.target.value })} spellCheck={false} /></label></li>
        {toggle("zhNames", "中文船名")}{toggle("karma", "显示人品")}{toggle("yuyuko", "近7天战绩")}
      </ul>
    </>
  );
}

export function App() {
  const [view, setView] = useState<View>("focus");
  const [opened, setOpened] = useState<HistoryEntry | null>(null);
  const [prefs, setPrefs] = useState<AppPrefs>({ zhNames: true, gameDir: "D:\\World_of_Warships", karma: true, yuyuko: true });
  const real = useServer();
  // in the app nothing is shown until there is a real battle; in a browser the sample stands in for it
  const source = real ?? (inApp ? null : { battle: sample, frames: liveSample });
  const b = opened?.battle ?? source?.battle;
  const battle = b ? withZh(b, prefs.zhNames) : null;
  const frames = opened ? [] : source?.frames ?? [];
  const n = battle && now(battle, frames); // no frames for a past battle: it must not read as live
  const past = usePast<Point>(opened?.id, "curve"), did = usePast<PlayerNow>(opened?.id, "players");

  // mini panel: remembered across restarts; the window shrinks and stays on top while it is on
  const [mini, setMiniState] = useState(() => localStorage.getItem("mini") === "1");
  const toMini = (on: boolean) => { localStorage.setItem("mini", on ? "1" : "0"); setMini(on); setMiniState(on); };
  useEffect(() => { if (mini) setMini(true, false); }, []); // re-apply the small window after a restart
  useEffect(() => { document.documentElement.classList.toggle("mini-mode", mini); }, [mini]); // see .mini-mode in styles.css

  // the window is as tall as what is on show: it grows with the roster or an opened player and shrinks back after
  const pane = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (mini) return;
    const o = new ResizeObserver(() => fitHeight(pane.current!.offsetHeight));
    o.observe(pane.current!);
    return () => o.disconnect();
  }, [mini]);

  if (mini) return <Mini b={battle} n={n} exit={() => toMini(false)} drag={drag} />;

  const go = (v: View) => { if (v === "history" || v === "settings") setOpened(null); setView(v); };
  const key = battle?.date_time; // a new battle starts with every player closed
  return (
    <div className="app">
      {battle && n ? <Standing b={battle} n={n} curve={opened ? past : points(frames)} duration={opened?.duration} sample={!real && !opened} result={opened?.result} />
        : <aside className="side even"><h1>等待对局</h1></aside>}
      <main>
        <div ref={pane} className="pane">
          <nav>
            {opened && <button className="back" onClick={() => go("history")}>← 历史</button>}
            {TABS.map(([v, text]) => <button key={v} className={view === v ? "on" : ""} onClick={() => go(v)}>{text}</button>)}
            <span>
              {!opened && <button className={view === "history" ? "on" : ""} onClick={() => go("history")}>历史</button>}
              <button className={view === "settings" ? "on" : ""} onClick={() => go("settings")}>设置</button>
              <button onClick={() => toMini(true)}>小窗</button>
            </span>
          </nav>
          {real && !opened && battle && TABS.some(([v]) => v === view) &&
            <Failed b={battle} refresh={() => fetch(SERVER + "/refresh", { method: "POST" }).catch(() => {})} />}
          {view === "history" ? <History open={h => { setOpened(h); setView("focus"); }} />
            : view === "settings" ? <Settings prefs={prefs} setPrefs={setPrefs} />
            : !battle || !n ? <p className="note">进入对局后自动显示</p>
            : view === "roster" ? <Roster key={key} b={battle} n={n} did={opened ? did : n.did} prefs={prefs} />
            : view === "numbers" ? <Numbers b={battle} n={n} />
            : <Focus b={battle} n={n} />}
        </div>
      </main>
    </div>
  );
}
