import { useState, type ReactNode } from "react";
import { analyse, isBot, thin, top2, type Now, type Point } from "./analysis.ts";
import { chance, int, keyFigure, KIND_ZH, mapName, mmss, pct, pp, shipName, tone, wan } from "./format.ts";
import type { BattleView, Player, PlayerNow, ShipWeight } from "./types.ts";
import type { Result } from "./data.ts";

export interface Prefs { karma: boolean; yuyuko: boolean }
/** Is the server still fetching this ("stats" / "extras") for a row, or for any row of the battle? */
const waits = (x: { pending?: string[] }, what: string) => !!x.pending?.includes(what);
const Spin = () => <i className="spin" title="读取中" />;
const everyone = (b: BattleView) => [...b.allies.players, ...b.enemies.players];
const playerOf = (b: BattleView, w: ShipWeight) => everyone(b).find(p => p.account_id === String(w.account));

/** The left column: its colour alone says how the battle stands. */
export function Standing({ b, n, curve, duration, sample, result }: { b: BattleView; n: Now; curve: Point[]; duration?: number | null; sample?: boolean; result?: Result }) {
  const f = n.frame;
  // a battle from the history is named by how it ended; the number stays the pre-battle forecast
  const past = result && { win: ["胜", "ally"], loss: ["负", "enemy"], draw: ["平", "even"] }[result];
  const [text, side] = past || [n.text, n.side];
  // a past battle is drawn over its whole length, so a recording that started late or broke off leaves that part empty
  const run = thin(curve), stop = run.at(-1)?.[0] ?? 0, end = Math.max(duration ?? 0, stop) || 1;
  const my = f?.my_team ?? 0, us = n.own?.division ? "车队" : "我";
  // the forecast needs every player's stats: until then count them in
  const all = everyone(b), left = all.filter(p => waits(p, "stats")).length, loading = left > 0 && n.p == null;
  return (
    <aside className={`side ${side}`}>
      <h1>{loading ? "读取战绩" : text}</h1>
      <b>{loading ? `${all.length - left}/${all.length}` : chance(n.p)}</b>
      {run.length > 1 && (
        <svg viewBox="0 -2 300 104" preserveAspectRatio="none">
          <line x1="0" x2="300" y1="50" y2="50" />
          <polyline points={run.map(([sec, p]) => `${(sec / end) * 300},${(1 - p) * 100}`).join(" ")} />
        </svg>
      )}
      {run.length > 1 && end - stop > 15 && <small>记录到 {mmss(stop)}</small>}
      {n.weighed && f?.risk && <div><span>2分钟连沉风险</span><b>{pct(f.risk.ours * 100, 0)}</b><small>连沉后约 {pct(f.risk.after * 100, 0)}</small></div>}
      {n.own && !loading && <>
        {!n.weighed && !n.ended && <div><span>{us}换路人</span><b>{pct(n.own.without * 100, 0)}</b></div>}
        <div><span>{us}得扛{n.weighed && n.own.target > 0 && <small>已打出 {pct((n.own.dealt / n.own.target) * 100, 0)}</small>}</span><b>{pp(n.own.with - n.own.without, 0)}</b></div>
      </>}
      <p>
        <span>{sample && "样例　"}{mapName(b.map)}</span>
        <span>{f?.sec ? `${mmss(f.sec)}　${f.score[my] ?? "–"} : ${f.score[1 - my] ?? "–"}` : "开局预测"}</span>
      </p>
    </aside>
  );
}

const List = ({ title, note, children }: { title: string; note?: string; children: ReactNode }) => (
  <>
    <h2>{title}<small>{note}</small></h2>
    <ul className="card rows">{children}</ul>
  </>
);
const Line = ({ p, v, side }: { p?: Player; v: string; side?: string }) => (
  <li><b className="ell">{p ? shipName(p) : "?"}</b><em>{p && KIND_ZH[p.ship.kind]}</em><strong className={side}>{v}</strong></li>
);

/** 重点: whom to fear and whom to hunt; once the live weights exist, whom to sink first and whom to keep alive. */
export function Focus({ b, n }: { b: BattleView; n: Now }) {
  if (n.weighed)
    return (
      <>
        <List title="先打" note="击沉后胜率变化">{top2(n.frame!.ship_weights, false).map(w => <Line key={w.account} p={playerOf(b, w)} v={pp(w.dp)} side="us" />)}</List>
        <List title="要保" note="沉没后胜率变化">{top2(n.frame!.ship_weights, true).map(w => <Line key={w.account} p={playerOf(b, w)} v={pp(w.dp)} side="them" />)}</List>
      </>
    );
  if (waits(b, "stats")) return <p className="note"><Spin />读取战绩</p>;
  const a = analyse(b);
  return (
    <>
      <List title="小心">{a.threats.map((p, i) => <Line key={i} p={p} v={keyFigure(p)} />)}</List>
      <List title="好打">{a.soft.map((p, i) => <Line key={i} p={p} v={keyFigure(p)} />)}</List>
    </>
  );
}

/** Players whose lookup failed, and the button that asks the server for them again; nothing when all were read. */
export function Failed({ b, refresh }: { b: BattleView; refresh: () => void }) {
  const failed = everyone(b).filter(p => p.status === "unavailable");
  if (!failed.length || waits(b, "stats")) return null;
  return <p className="failed">{failed.length} 人战绩读取失败{failed.some(p => waits(p, "stats")) ? <Spin /> : <button onClick={refresh}>重试</button>}</p>;
}

/** The client does not see every hit: without the real number a player has dealt this much or more. */
const dealt = (d: PlayerNow) => wan(d.damage) + (d.exact ? "" : "+");
const STATUS: Record<string, string> = { hidden: "隐藏", "not-found": "未找到", bot: "机器人", unavailable: "失败" };
const Score = ({ p }: { p: Player }) =>
  p.status === "bot" || (waits(p, "stats") === false && p.status !== "ready") ? <span className="s q">{STATUS[p.status] ?? "–"}</span>
  : waits(p, "stats") ? <span className="s"><Spin /></span>
  : isBot(p) ? <span className="s q">挂机</span>
  : p.score == null ? <span className="s q">–</span>
  : <span className="s" style={{ color: tone(p.score) }}>{int(p.score)}</span>;

function Detail({ p, hp, did, prefs }: { p: Player; hp: ShipWeight | null | undefined; did?: PlayerNow; prefs: Prefs }) {
  const s = p.ship_stats, o = p.overall, r = p.recent, late = waits(p, "extras") ? <Spin /> : null;
  const cells: [string, ReactNode][] = [];
  if (hp !== undefined) cells.push(["剩余血量", hp ? (hp.seen ? pct(hp.hp * 100, 0) : "未点亮") : "已沉"]);
  if (did) cells.push(["本局伤害", dealt(did)]);
  if (did?.sunk != null) cells.push(["沉没时间", mmss(did.sunk)]);
  if (did?.blame) cells.push(["同水平沉没", mmss(Math.round(did.blame[0]))], ["同水平伤害", wan(did.blame[1])]);
  if (o) cells.push(
    ["本船场次", int(s?.battles ?? 0)], ["本船胜率", pct(s?.win_rate)], ["本船场均", wan(s?.avg_damage)],
    ["总场次", int(o.battles)], ["总胜率", pct(o.win_rate)], ["PR", int(o.pr)], ["单排胜率", pct(o.solo_win_rate)],
  );
  if (o && prefs.karma) cells.push(["人品", p.karma ?? late ?? "–"]);
  if (o && prefs.yuyuko) {
    if (r) cells.push(["近7天场次", int(r.battles)], ["近7天胜率", pct(r.win_rate)], ["近7天场均", wan(r.avg_damage)]);
    else cells.push(["近7天", late ?? "无数据"]);
  }
  const why = p.error ?? (o || waits(p, "stats") ? null : { hidden: "隐藏战绩", "not-found": "未找到玩家", bot: "机器人", unavailable: "读取失败" }[p.status as string]);
  return (
    <div className="detail">
      <h3 className="ell">{p.name}{p.flags.division_carried && <i>车队带</i>}{p.flags.seal_club && <i>炸鱼</i>}</h3>
      {why && <p>{why}</p>}
      {cells.map(([k, v]) => <div key={k}><span>{k}</span><b>{v}</b></div>)}
    </div>
  );
}

/** 阵容: both teams face to face, ship against ship of the same class; a click opens that player. */
export function Roster({ b, n, did: all, prefs }: { b: BattleView; n: Now; did?: PlayerNow[]; prefs: Prefs }) {
  const [open, setOpen] = useState("");
  const A = b.allies.players, E = b.enemies.players;
  // a ship that no longer has a live weight has been sunk; before the first frame nobody has one
  const alive = n.frame && !n.ended && n.frame.ship_weights.length ? n.frame.ship_weights : null;
  const hpOf = (p: Player) => alive && p.account_id ? alive.find(w => String(w.account) === p.account_id) ?? null : undefined;
  const didOf = (p: Player) => p.account_id ? all?.find(x => String(x.account) === p.account_id) : undefined;
  const cell = (p: Player | undefined, id: string) => {
    if (!p) return;
    const did = didOf(p);
    return (
      <button className={`c ${id[0] === "e" ? "e" : ""} ${p.is_self ? "self" : ""} ${hpOf(p) === null || did?.sunk != null ? "dead" : ""} ${open === id ? "open" : ""}`} onClick={() => setOpen(open === id ? "" : id)}>
        <span className="n ell">{shipName(p)}</span>{did && (did.blame ? <em><i>战犯</i></em> : <em className="did">{dealt(did)}</em>)}<Score p={p} />
      </button>
    );
  };
  return (
    <div className="card pad roster">
      <header><span className="us">我方</span><span className="them">敌方</span></header>
      {Array.from({ length: Math.max(A.length, E.length) }, (_, i) => {
        const kind = (A[i] ?? E[i]).ship.kind, prev = i ? (A[i - 1] ?? E[i - 1]).ship.kind : kind;
        const p = open === `a${i}` ? A[i] : open === `e${i}` ? E[i] : undefined;
        return (
          <div key={i} className={kind !== prev ? "g" : ""}>
            <div className="r">{cell(A[i], `a${i}`) ?? <span />}{cell(E[i], `e${i}`)}</div>
            {p && <Detail p={p} hp={hpOf(p)} did={didOf(p)} prefs={prefs} />}
          </div>
        );
      })}
    </div>
  );
}

const OWNER = { ally: "我方", enemy: "敌方", neutral: "中立" };

/** 数据: the two sides in numbers, and what each zone is worth while the battle runs. */
export function Numbers({ b, n }: { b: BattleView; n: Now }) {
  if (waits(b, "stats")) return <p className="note"><Spin />读取战绩</p>;
  const { allies: a, enemies: e, win } = b;
  const share = (p: number | null | undefined) => p == null ? ["–", "–"] : [pct(p * 100), pct(100 - p * 100)];
  const bots = [a, e].map(t => t.players.filter(isBot).length);
  const rows: [string, string, string][] = [
    ["开局预测", ...share(win?.margin)] as [string, string, string],
    ["综合均分", int(a.avg_score), int(e.avg_score)],
    ["平均胜率", pct(a.avg_win_rate), pct(e.avg_win_rate)],
    ["同船场均比", a.avg_damage_ratio?.toFixed(2) ?? "–", e.avg_damage_ratio?.toFixed(2) ?? "–"],
    ...analyse(b).classes.map(c => [`${KIND_ZH[c.kind] ?? c.kind}均分`, int(c.ally), int(c.enemy)] as [string, string, string]),
  ];
  const risk = n.weighed ? n.frame!.risk : null;
  if (n.own) rows.splice(1, 0, [`${n.own.division ? "车队" : "我"}换路人`, ...share(n.own.without)] as [string, string, string]);
  if (risk) rows.unshift(["2分钟连沉风险", pct(risk.ours * 100, 0), pct(risk.theirs * 100, 0)]);
  if (bots[0] + bots[1]) rows.push(["挂机", String(bots[0]), String(bots[1])]);
  return (
    <>
      <ul className="card pad cmp">{rows.map(([k, x, y]) => <li key={k}><b>{x}</b><span>{k}</span><b>{y}</b></li>)}</ul>
      {n.weighed && n.frame!.zone_weights.length > 0 && (
        <List title="占点" note="易手后胜率变化">
          {n.frame!.zone_weights.map(z => (
            <li key={z.zone}><b>{"ABCDEFGH"[z.zone]}</b><em>{OWNER[z.owner]}</em>
              <strong>{z.if_ours != null && <span className="us">占 {pp(z.if_ours)}</span>}{z.if_theirs != null && <span className="them">丢 {pp(z.if_theirs)}</span>}</strong>
            </li>
          ))}
        </List>
      )}
    </>
  );
}

/** Mini panel: our win chance and two enemy ships, for the small always-on-top window. */
export function Mini({ b, n, exit, drag }: { b: BattleView | null; n: Now | null; exit: () => void; drag: () => void }) {
  return (
    // press and hold drags the window; a double press restores (an OS drag swallows the dblclick event itself)
    <div className={`mini ${n?.side ?? "even"}`} title="按住拖动，双击还原"
      onMouseDown={e => { if ((e.target as HTMLElement).closest("button")) return; if (e.detail === 2) exit(); else drag(); }}>
      <header>{b && n ? <><b>{chance(n.p)}</b><span>{n.text}</span></> : <span>等待对局</span>}<button onClick={exit}>还原</button></header>
      {b && n && !n.ended && (
        <ul>
          {n.weighed ? top2(n.frame!.ship_weights, false).map(w => { const p = playerOf(b, w); return <li key={w.account}><span className="ell">{p ? shipName(p) : "?"}</span><span>{pp(w.dp)}</span></li>; })
            : waits(b, "stats") ? <li>读取战绩</li>
            : analyse(b).threats.slice(0, 2).map((p, i) => <li key={i}><span className="ell">{shipName(p)}</span><span>{keyFigure(p)}</span></li>)}
        </ul>
      )}
    </div>
  );
}
