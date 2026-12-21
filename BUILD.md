# 编译手册

## 环境

- Windows 10 / 11，64 位。
- Rust 稳定版，MSVC 工具链(`stable-x86_64-pc-windows-msvc`)。发布版是用 Rust 1.99.1 编的，更旧的版本没有试过。
- Visual Studio Build Tools 的「使用 C++ 的桌面开发」(链接器和 Windows SDK)。
- Git。界面工具包 [windows-widget-kit](https://github.com/Simohara/windows-widget-kit) 由 cargo 按 `crates/radar-app/Cargo.toml` 里钉住的提交自动拉取，不用手动下载。

## 编译桌面程序

```powershell
git clone https://github.com/Simohara/potato-radar
```

```powershell
cargo build --release -p radar-app --target-dir target/portable
```

产物是 `target\portable\release\radar-app.exe`，单个文件，约 14 MB；从头编约 1 分半钟。

## 胜率计算和实体定义

胜率计算是预编译好的 `crates/radar-model-sys/lib/x86_64-pc-windows-msvc/radar_model.lib`，编译时直接链接，不用另外准备文件，只支持 Windows x64。

读对局要用游戏的实体定义（公开仓库不包含这些文件）。编译时 `crates/radar-app/build.rs` 从 `RADAR_MODELS`(默认 `%LOCALAPPDATA%\potato-radar\model\export`)下的 `defs\<游戏版本>.json` 把它嵌进 exe；没有时编译照样通过，只会打印警告，但编出来的程序**只能显示开局预估胜率，2 分钟后不会有实时预测，结算后也看不到每个人的表现**（结算回填依赖对局中记录的实况帧）。需要完整功能请直接使用 Releases 里的 exe，或在编译/运行前把对应版本的 `defs\<游戏版本>.json` 放到 `RADAR_MODELS`（默认 `<数据目录>\model\export\defs\`，即 `%LOCALAPPDATA%\potato-radar\model\export\defs\`）。

## 测试

```powershell
cargo test --workspace
```

- 出图的测试默认不跑，要加 `-- --include-ignored`，图片写到 `target\shots\`。
- 有几项测试要用作者本机的对局留底，找不到时会直接跳过并算通过。

## 命令行

不开窗口、只打印一局的数据：

```powershell
cargo run --release -p radar-cli -- --karma --pretty
```

不给文件时读游戏 `replays` 目录下最新的对局；`--region ASIA|NA|EU|RU` 指定区服，`--game 目录` 指定游戏位置。

程序每次启动都会自己去拉最新的船表和船强弱表，exe 里带的那份只是拉不到时的底。

## 发布

把 `radar-app.exe` 单独发，或者压成 zip。程序没有别的文件。
