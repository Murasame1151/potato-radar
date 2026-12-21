# 胜率与预测模块数据传入 / 传出接口文档

> **重要说明（2026-12-21 起生效）**
>
> - 同目录下的 `radar_model.lib` **（过时）** 为旧版预编译静态库，仅原位保留以方便研究与编译参考，不再随新版本更新，也不用于新版本正式构建。
> - 自 2026-12-21 起，新版本的胜率模块与预测模块（含预编译链接件）仅保留在开发者本机，不再公开到 GitHub。
> - 当运行环境链接的是旧版库或未包含新版操作码的库时，宿主程序会在启动探测阶段自动识别并关闭新版通道、回退到旧路径。
> - 本文档仅说明数据传入 / 传出边界契约与回退规则，不包含任何内部模型结构、特征工程、权重或训练细节。

---

## 1. C ABI 与 `Wire` 字节编解码

边界定义位于 `crates/radar-model-sys`（`no_std` + `alloc`）。模块与宿主之间不共享内存布局、不传递字段名，所有数据均以小端扁平字节流（`Wire`）在边界传输。

### 1.1 导出符号（共 5 个）

| 符号 | 签名 | 说明 |
|---|---|---|
| `rm_call` | `(op: u32, input: *const u8, len: usize, out: *mut Buf) -> i32` | 无状态调用；返回 `0` 表示成功，非 `0` 表示拒绝或不支持 |
| `rm_feed_new` | `() -> *mut c_void` | 创建单局状态句柄（失败返回空指针） |
| `rm_feed` | `(feed: *mut c_void, op: u32, input: *const u8, len: usize, out: *mut Buf) -> i32` | 对局态调用；返回 `0` 表示成功，非 `0` 表示拒绝或不支持 |
| `rm_feed_free` | `(feed: *mut c_void)` | 释放单局状态句柄 |
| `rm_free` | `(ptr: *mut u8, len: usize)` | 释放模块内部分配的输出缓冲区 `Buf { ptr, len }` |

### 1.2 `Wire` 编码规则

- **整数与浮点**：`u8`、`u16`、`u32`、`u64`、`i16`、`i32`、`i64`、`f32`、`f64` 均按小端字节序（little-endian）编码；`usize` 编成 `u64`。
- **布尔与单元类型**：`bool` 编为 `0u8` / `1u8`；`()` 不写入字节。
- **可选值 `Option<T>`**：`None` 写 `0u8`；`Some(v)` 写 `1u8` 后跟 `v`。
- **变长容器**：`Vec<T>`、`String`（UTF-8 字节）、`BTreeMap<K, V>` 均先写 `u32` 长度，再依次写入元素。
- **定长前缀容器**：`Rows8<T>` 先写 `u8` 长度，`Rows16<T>` 先写 `u16` 长度。
- **结构体**：按声明字段顺序依次拼接，无对齐填充、无字段名。

### 1.3 构建与库标识

- 默认链接 `crates/radar-model-sys/lib/<target>/radar_model.lib`；可通过环境变量 `RADAR_MODEL_LIB_DIR` 指向本机新版库目录。
- `LIB_ID`（编译期环境变量 `RADAR_MODEL_LIB_ID`）为所链接 `.lib` 文件全字节的 64 位 FNV-1a 十六进制摘要，用于区分模块构建版本（如个人修正缓存版本隔离）。

---

## 2. 新版胜率预测会话接口（`joint`，`crates/radar-model-sys/src/joint.rs`）

单局通过 `Feed` 句柄驱动，由 `crates/radar-joint` 封装。

### 2.1 能力探测与自动降级

1. 会话初始化或后台预热（`crates/radar-cli/src/preload.rs`）调用 `READY (0x4a00)`，传入 `()`，期望返回 `u32` 版本号 `VERSION = 0x4a040119`。
2. 若返回非 `0` 状态码或版本号不匹配，`warm_up()` 返回 `false`，宿主自动禁用新版预测通道并记录原因（如 `not_ready`），不影响旧路径运行。
3. 可通过环境变量 `RADAR_JOINT=0` 显式关闭新版联合会话。
4. 局中若视角切换（`viewpoint_changed`）、区服/模式不支持（`ru_unsupported`、`cw_unsupported`）或会话拒绝，自动降级为禁用状态并清空展示通道。

### 2.2 操作码表（经 `rm_feed`）

| 常量 | 操作码 | 传入类型 | 传出类型 | 说明 |
|---|---|---|---|---|
| `READY` | `0x4a00` | `()` | `u32` | 能力探测，匹配 `VERSION (0x4a040119)` |
| `BEGIN` | `0x4a01` | `Start` | `()` | 初始化单局会话 |
| `PUSH` | `0x4a02` | `(u64, String)` | `Update` | 按序推送 `(sequence, packet_json)` |
| `END` | `0x4a03` | `()` | `Update` | 结束会话并获取最终状态 |
| `RESET` | `0x4a04` | `()` | `()` | 重置联合会话状态 |
| `PREVIEW` | `0x4a05` | `()` | `Option<f64>` | 读取当前倒计时前缀的开局预测胜率 |

### 2.3 传入数据结构

- **`Start`**：
  - `start_utc: u64`（对局开始 UTC 时间戳，秒）
  - `region: String`（区服标识，如 `"ASIA"`、`"EU"`、`"NA"`、`"CN"`、`"RU"`）
  - `modern: bool`
  - `header: String`（JSON 字符串，结构见下）
- **`header` JSON 结构**（由 `JointRunner::build_header` 构造）：
  - `battle.allies.players[]` / `battle.enemies.players[]`：`{ account_id, ship: { id, tier, kind }, is_self }`
  - `research.battle_meta`：对局元数据（`service`、`match_group`、`source_kind`、规则字段及 `team_size_actual: [team0, team1]`）
  - `research.roster[]`：每位玩家 `{ vehicle_id, account_id, team_id, is_self, ship_id, prebattle_id_start, tier, kind }`
  - `research.inputs`：`[]`
  - 校验约束：每方 `1..=12` 人，非零且唯一的 `account_id` / `vehicle_id`，全局恰好 `1` 个 `is_self`，`kind` 属于 `Destroyer | Cruiser | Battleship | AirCarrier | Submarine`。
- **`PUSH` 传入 `(sequence: u64, packet: String)`**：
  - `sequence`：单调递增帧序号（从 `1` 开始）。
  - `packet`：按到达顺序排好序的 JSON 包，含：
    - `clock: f64`（对局时钟秒数）
    - `live: Object`（含 `stage`、`sec`、`my_team`、`players[]`、`named: [f64; 2]` 等实时帧子集）
    - `callbacks: Array`（经释放门限放行的按序观测回调）
    - `inputs: Array`（已补齐 `account_id` 的玩家输入记录）
    - `maxima: Array`（`[vehicle_id, max_hp, at_ms, battle_sec]`）
    - `break_ms: i64`（可选，时钟回退边界毫秒）

### 2.4 传出数据结构

- **`Prediction`**：`{ second: i32, arrival_ms: u32, p: f64 }`
- **`Update`**：
  - `sequence: u64`
  - `opening: Option<f64>`（开局胜率）
  - `five: Option<f64>`（5 分钟节点胜率）
  - `has_credit: bool`
  - `predictions: Vec<Prediction>`（新增或更新的预测曲线点）
  - `ended: bool`

---

## 3. 新版实时伤害预测接口（`damage`，`crates/radar-model-sys/src/damage.rs`）

与胜率预测共享同一个 `Feed` 句柄；当 `damage_step` 失败时调用 `DAMAGE_RESET` 停用伤害通道，不影响已产出的胜率预测。

### 3.1 适用前提

- 非 `RU` 区、WG 随机战实况（`service == "wg" && match_group == "pvp" && source_kind == "live"`）。
- 完整 24 席阵容（0..23 槽位顺序固定，不含账号 ID）：恰好 `1` 个 `observer`，`side == true` 共 `12` 席。

### 3.2 操作码表（经 `rm_feed`）

| 常量 | 操作码 | 传入类型 | 传出类型 | 说明 |
|---|---|---|---|---|
| `DAMAGE_BEGIN` | `0x4400` | `DamageRoster` | `()` | 初始化单局伤害预测会话 |
| `DAMAGE_STEP` | `0x4401` | `DamageFrame` | `DamageSnapshot` | 推进一个完整对局秒并读取预测快照 |
| `DAMAGE_READ` | `0x4402` | `()` | `Option<DamageSnapshot>` | 只读当前快照，不改变状态 |
| `DAMAGE_RESET` | `0x4403` | `()` | `()` | 仅重置伤害会话，不重置胜率会话 |

### 3.3 传入数据结构

- **`DamageRoster([DamageSeat; 24])`**：`Wire` 编码以固定 6 字节魔数头 `D15I\x01\x18` 开头。
  - `DamageSeat`：`{ observer: bool, side: bool, kind: u8, tier: u8, ship: u32 }`
  - `kind`：`0..=4` 依次对应 `DD / CA / BB / CV / SS`，未知为 `255`；`tier`：`1..=254`，未知为 `255`；`ship`：本局局部船型编号（从 `1` 开始，不含账号 ID）。
- **`DamageFrame`**：
  - `second: i32`、`observed_ms: i32`、`seq: i32`、`broken: bool`
  - 按 24 席对齐数组：`direct: [i32; 24]`、`credit: [i32; 24]`、`exact: [bool; 24]`、`sunk: [i16; 24]`、`blame: [bool; 24]`
  - `named: [f32; 2]`（按己方 / 敌方顺序）
  - `events: Vec<DamageEvent>`：仅包含新到达的观测事件（`seq, at_ms, second, seat, actor, kind`；未知席位为 `255`；`kind` 标签 `0..=11`：`Clock`、`Health(f64, f64)`、`MaxHp(f64)`、`Sight(f64)`、`Motion(f64, f64)`、`Position(f64, f64)`、`Own`、`Damage(f64)`、`Death(f64, f64)`、`Gun(f64, f64)`、`Shot(f64, f64)`、`Air(f64)`）
  - `bases: Rows8<(u8, f64, i32, i32)>`：`(seat, max_hp, observed_ms, battle_second)`
  - `revisions: Rows16<DamageRevision>`：战绩补齐修订（含 `before_frame`、`applied_sec`、`applied_utc_ms`、`rows: Rows16<DamageProfile>`，其中 `DamageProfile` 含 `DamageStats` 与基础统计，缺失数值用 `NaN`）。

### 3.4 传出数据结构

- **`DamageSnapshot`**：
  - `second: i32`、`observed_ms: i64`、`seq: i64`
  - `points: [i32; 24]`：与 `DamageRoster` 槽位 `0..23` 一一对应；`-1` 表示本人，`0` 表示尚未上报，正数为累计预测伤害。

---

## 4. 既有胜率模块与单帧扩展接口（`crates/radar-model-sys/src/{lib,types,j04}.rs`）

完整结构体字段定义见 `crates/radar-model-sys/src/types.rs` 与 `crates/radar-model-sys/src/j04.rs`。

### 4.1 无状态调用（`rm_call`，`op::1..10`）

| 常量 | 操作码 | 传入类型 | 传出类型 | 用途 |
|---|---|---|---|---|
| `op::INFO` | `1` | `()` | `Info` | 查询可用模型能力开关 |
| `op::MARGIN` | `2` | `(Vec<Token>, String)` | `Option<f64>` | 旧版赛前胜率模型 |
| `op::THRESHOLDS` | `3` | `()` | `Option<Thresholds>` | 预警与爆发阈值 |
| `op::DUE` | `4` | `Vec<DueIn>` | `Vec<DueOut>` | 赛后应打伤害基线 |
| `op::BLAME_AFTER` | `5` | `Vec<(Token, f64, f64)>` | `Vec<Option<([f64; 2], f64)>>` | 战后战犯重判 |
| `op::BLAME_CLEARED` | `6` | `(f64, f64)` | `bool` | 结算伤害是否洗脱战犯 |
| `op::FORECAST` | `7` | `ForecastIn` | `Option<f64>` | 方案 A 赛前胜率 |
| `op::HYPER` | `8` | `u8` | `Option<Hyper>` | 个人修正适配器超参 |
| `op::LEARN` | `9` | `LearnIn` | `Option<LearnOut>` | 个人修正离线学习 |
| `op::STEP` | `10` | `StepIn` | `(bool, Adapter)` | 个人修正单局步进 |

### 4.2 对局态调用（`rm_feed`，`feed_op::1..11`）

| 常量 | 操作码 | 传入类型 | 传出类型 | 用途 |
|---|---|---|---|---|
| `feed_op::PLAYERS` | `1` | `(Vec<(Option<i64>, Token)>, Vec<(i64, DueSeat)>, Vec<(i64, Who)>)` | `()` | 注入阵容战绩 |
| `feed_op::PLAN_VIEW` | `2` | `PlanView` | `()` | 刷新方案 A 席位视图 |
| `feed_op::FULL` | `3` | `(FullInputs, u32)` | `Vec<Event>` | 注入完整版输入并返回事件 |
| `feed_op::PERSONAL` | `4` | `Option<Personal>` | `()` | 注入个人修正状态 |
| `feed_op::FRAME` | `5` | `FrameIn` | `FrameOut` | 每秒推算实时胜率与权重 |
| `feed_op::ALERTS` | `6` | `(Vec<RosterRow>, Sample, Option<Sample>)` | `Vec<Alert>` | 随机/排位实时预警 |
| `feed_op::PLAN` | `7` | `(u8, bool)` | `bool` | 选择本局方案 A 模式 |
| `feed_op::ALIKE` | `8` | `()` | `()` | 军团战均等化标记 |
| `feed_op::UNDO` | `9` | `(i64, f64, Record, Vec<(u32, i64)>)` | `Vec<f64>` | 军团战血量胜率归因 |
| `feed_op::CLAN_ALERTS` | `10` | 7 元组（见 `lib.rs`） | `Vec<Alert>` | 军团战实时预警 |
| `feed_op::J04_FRAME` | `11` | `(FrameIn, J04Frame)` | `FrameOut` | 单帧扩展预测输入（非 `0` 返回码对应 `J04CallError::Rejected`） |

`J04Frame` 包含：`mode: J04Mode`、`source: J04Source (Live=0 | ImportedReplay=1)`、`region: String`、`display_ms: u32`、`duration: Option<i64>`、`left: Option<i64>`、`rules: Option<J04Rules>`、`zones: Vec<J04Zone>`、`ships: Vec<J04Ship>`、`events: Vec<J04Event>`、`pregame: Option<J04Pregame>`。

---

## 5. 后台到前端的只读输出（`JointDisplay`）

`crates/radar-cli/src/joint.rs` 维护只读显示结构 `JointDisplay`，经本机 HTTP 接口 `joint` 字段输出给前端界面，绝不回写进 `LiveModel`、历史日志或上传研究包：

```json
{
  "rev": 1,
  "active": true,
  "lib_id": "<16位十六进制FNV-1a>",
  "p": 0.54,
  "opening": 0.52,
  "five": 0.58,
  "has_credit": true,
  "curve": [[120, 120500, 0.54]],
  "damage_est": [[1000001, 45200]],
  "d19_stop": null
}
```

- `curve`：按对局秒数排序的 `(second, arrival_ms, p)` 三元组列表。
- `damage_est`：按非零唯一 `account_id` 索引的正数预测伤害 `(account_id, points)` 列表（已过滤本人 `-1` 与未上报 `0`）。
- `d19_stop`：实时伤害预测停用原因（正常运行时为 `null`）。
