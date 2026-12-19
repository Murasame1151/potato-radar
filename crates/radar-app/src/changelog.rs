//! in for the window after an update; a newer release's comes signed in its `latest.json`, for the window before.
use crate::lang::Lang;
use crate::update::newer;

/// The release notes as this build was made with them.
pub const OWN: &str = include_str!("../assets/changelog.txt");

#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub enum Kind {
    Heed,
    New,
    Better,
    Fix,
}
impl Kind {
    pub const ALL: [Kind; 4] = [Kind::New, Kind::Better, Kind::Fix, Kind::Heed];
    /// Its name in the file, and in the window (through `lang::t`).
    pub fn name(self) -> &'static str {
        match self {
            Kind::New => "新功能",
            Kind::Better => "改进",
            Kind::Fix => "修复",
            Kind::Heed => "注意",
        }
    }
}

/// Simplified Chinese, then English, Japanese and Traditional, as `Lang` counts them; a missing one is "".
type Says = [String; 4];

fn said(says: &Says, lang: Lang) -> &str {
    Some(says[lang as usize].as_str()).filter(|s| !s.is_empty()).unwrap_or(&says[0])
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub kind: Kind,
    says: Says,
    /// The points under it ("  - "), each in the four languages too.
    subs: Vec<Says>,
    /// The picture under it ("  img <name> <sha256>", and "  img-tw|img-en|img-ja …" for a language's own), as `Lang`
    /// counts them: a file of the release's own small zip, taken only with that hash (`news.rs`).
    pub imgs: [Option<(String, String)>; 4],
}
impl Item {
    /// In `lang`, else in Chinese; split into the bold lead (up to its colon) and the rest.
    pub fn text(&self, lang: Lang) -> (&str, &str) {
        split(said(&self.says, lang))
    }
    /// Its picture (name, hash) in `lang`, else the Chinese one.
    pub fn img(&self, lang: Lang) -> Option<&(String, String)> {
        self.imgs[lang as usize].as_ref().or(self.imgs[0].as_ref())
    }
    /// The points under it, in `lang` (else in Chinese).
    pub fn subs(&self, lang: Lang) -> impl Iterator<Item = &str> {
        self.subs.iter().map(move |s| said(s, lang))
    }
}

/// `s` split into the bold lead (up to its colon) and the rest.
pub fn split(s: &str) -> (&str, &str) {
    match s.find('：').map(|i| i + '：'.len_utf8()).or_else(|| s.find(": ").map(|i| i + 2)) {
        Some(i) => s.split_at(i),
        None => ("", s),
    }
}

/// How a piece of a line is drawn: as it is, bold (`**…**`), or bold in the colour of the line's kind (`==…==`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mark {
    Plain,
    Bold,
    Hue,
}

pub fn runs(s: &str) -> Vec<(&str, Mark)> {
    let mut out = Vec::new();
    let (mut mark, mut rest) = (Mark::Plain, s);
    loop {
        let next = ["**", "=="].into_iter().filter_map(|m| rest.find(m).map(|i| (i, m))).min();
        let Some((i, m)) = next else {
            if !rest.is_empty() {
                out.push((rest, mark));
            }
            return out;
        };
        if i > 0 {
            out.push((&rest[..i], mark));
        }
        let this = if m == "**" { Mark::Bold } else { Mark::Hue };
        mark = if mark == this { Mark::Plain } else { this };
        rest = &rest[i + 2..];
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub version: String,
    pub date: String,
    pub items: Vec<Item>,
}

fn tongue(said: &str) -> Option<Lang> {
    match said.get(..3) {
        Some("en ") => Some(Lang::En),
        Some("ja ") => Some(Lang::Ja),
        Some("tw ") => Some(Lang::Tw),
        _ => None,
    }
}

/// The releases of `text`, newest first. Lines it does not know are passed over: a file from a later build may say more.
pub fn parse(text: &str) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    for line in text.lines() {
        if let Some(head) = line.strip_prefix("## ") {
            let (version, date) = head.trim().split_once(' ').unwrap_or((head.trim(), ""));
            out.push(Entry { version: version.into(), date: date.trim().into(), items: Vec::new() });
        } else if let Some(said) = line.strip_prefix("  ") {
            let Some(item) = out.last_mut().and_then(|e| e.items.last_mut()) else { continue };
            if let Some(said) = said.strip_prefix("  ") {
                // a sub-point's translation is indented twice
                if let (Some(sub), Some(lang)) = (item.subs.last_mut(), tongue(said)) {
                    sub[lang as usize] = said[3..].trim().into();
                }
            } else if let Some(zh) = said.strip_prefix("- ") {
                item.subs.push([zh.trim().into(), String::new(), String::new(), String::new()]);
            } else if let Some(img) = said.strip_prefix("img") {
                let lang = match img.get(..4) {
                    Some("-tw ") => Some(Lang::Tw),
                    Some("-en ") => Some(Lang::En),
                    Some("-ja ") => Some(Lang::Ja),
                    _ => img.starts_with(' ').then_some(Lang::Zh),
                };
                if let Some(lang) = lang {
                    let img = img[if lang == Lang::Zh { 1 } else { 4 }..].trim();
                    let (name, sha) = img.split_once(' ').unwrap_or((img, ""));
                    item.imgs[lang as usize] = Some((name.into(), sha.trim().into()));
                }
            } else if let Some(lang) = tongue(said) {
                item.says[lang as usize] = said[3..].trim().into();
            }
        } else if let (Some(e), Some((tag, zh))) = (out.last_mut(), line.split_once(' ')) {
            let kind = Kind::ALL.into_iter().find(|k| k.name() == tag).or((tag == "-").then_some(Kind::Better));
            if let Some(kind) = kind {
                e.items.push(Item { kind, says: [zh.trim().into(), String::new(), String::new(), String::new()], subs: Vec::new(), imgs: Default::default() });
            }
        }
    }
    out
}

/// The releases after `from` up to and with `to`, newest first: what an update from `from` to `to` brings.
pub fn between<'a>(log: &'a [Entry], from: &str, to: &str) -> Vec<&'a Entry> {
    log.iter().filter(|e| newer(&e.version, from) && !newer(&e.version, to)).collect()
}

/// How many lines of each kind, in `Kind::ALL`'s order, leaving out kinds with none.
pub fn counts(entries: &[&Entry]) -> Vec<(Kind, usize)> {
    Kind::ALL.into_iter().map(|k| (k, entries.iter().flat_map(|e| &e.items).filter(|i| i.kind == k).count())).filter(|c| c.1 > 0).collect()
}

/// A release's notes as `latest.json` has them for clients before the log: one release of plain lines.
pub fn plain(version: &str, notes: &[String]) -> Entry {
    let items = notes.iter().map(|n| Item { kind: Kind::Better, says: [n.clone(), String::new(), String::new(), String::new()], subs: Vec::new(), imgs: Default::default() }).collect();
    Entry { version: version.into(), date: String::new(), items }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "# header\n## 0.2.0 2026-12-20\n修复 卡顿：不卡了\n  tw 卡頓：不卡了\n  en Stutter: gone\n  ja カクつき：解消\n新功能 加了一个开关\n  en A switch\n?? unknown\n## 0.1.9 2026-12-19\n- 未判定的\n## 0.1.8 2026-12-18\n注意 已关闭：请重开\n";

    #[test]
    fn a_log_reads_with_its_languages_and_leads() {
        let log = parse(LOG);
        assert_eq!(log.iter().map(|e| (e.version.as_str(), e.date.as_str(), e.items.len())).collect::<Vec<_>>(), [("0.2.0", "2026-12-20", 2), ("0.1.9", "2026-12-19", 1), ("0.1.8", "2026-12-18", 1)]);
        let fix = &log[0].items[0];
        assert_eq!(fix.kind, Kind::Fix);
        assert_eq!(fix.text(Lang::Zh), ("卡顿：", "不卡了"));
        assert_eq!(fix.text(Lang::Tw), ("卡頓：", "不卡了"));
        assert_eq!(fix.text(Lang::En), ("Stutter: ", "gone"));
        assert_eq!(fix.text(Lang::Ja), ("カクつき：", "解消"));
        // no colon: no lead; no Japanese: the Chinese
        assert_eq!(log[0].items[1].text(Lang::Ja), ("", "加了一个开关"));
        assert_eq!(log[0].items[1].text(Lang::En), ("", "A switch"));
        assert_eq!((log[1].items[0].kind, log[2].items[0].kind), (Kind::Better, Kind::Heed));
    }

    #[test]
    fn points_pictures_and_marks_read() {
        let log = parse("## 0.2.0 2026-12-20\n注意 **代查**：要==开着==\n  en Urgent: keep it ==on==\n  - 不想传：去掉勾\n    en No upload: untick\n  - 第二点\n  img urgent.png 00ff\n  ?? later syntax\n");
        let i = &log[0].items[0];
        assert_eq!(i.text(Lang::En), ("Urgent: ", "keep it ==on=="));
        assert_eq!(i.subs(Lang::En).collect::<Vec<_>>(), ["No upload: untick", "第二点"]);
        assert_eq!(i.subs(Lang::Ja).next(), Some("不想传：去掉勾"));
        assert_eq!(i.img(Lang::En), Some(&("urgent.png".into(), "00ff".into())));
        assert_eq!(runs("**代查**：要==开着=="), [("代查", Mark::Bold), ("：要", Mark::Plain), ("开着", Mark::Hue)]);
        assert_eq!(runs("a**b"), [("a", Mark::Plain), ("b", Mark::Bold)]);
        assert_eq!(runs(""), []);
    }

    #[test]
    fn an_update_takes_the_releases_after_the_one_running_up_to_the_new_one() {
        let log = parse(LOG);
        let vs = |from, to| between(&log, from, to).iter().map(|e| e.version.as_str()).collect::<Vec<_>>();
        assert_eq!(vs("0.1.8", "0.2.0"), ["0.2.0", "0.1.9"]);
        assert_eq!(vs("0.1.9", "0.1.9"), Vec::<&str>::new());
        assert_eq!(vs("0.1.7", "0.1.9"), ["0.1.9", "0.1.8"]);
        // a pre-release of the next comes after the release before it, and before its own release
        assert_eq!(vs("0.1.9", "0.2.0-rc.1"), Vec::<&str>::new());
        assert_eq!(vs("0.2.0-rc.1", "0.2.0"), ["0.2.0"]);
        assert_eq!(counts(&between(&log, "0.1.7", "0.2.0")), [(Kind::New, 1), (Kind::Better, 1), (Kind::Fix, 1), (Kind::Heed, 1)]);
    }

    #[test]
    fn the_built_in_log_is_judged_and_whole() {
        let log = parse(OWN);
        assert!(log.len() >= 13 && log.iter().all(|e| !e.items.is_empty() && e.date.len() == 10));
        assert!(!OWN.lines().any(|l| l.starts_with("- ")), "run python tools/release.py notes");
        for e in &log {
            for i in &e.items {
                assert!(i.imgs.iter().flatten().all(|(_, sha)| sha.len() == 64), "{} {:?}", e.version, i.imgs);
                for says in std::iter::once(&i.says).chain(&i.subs) {
                    assert!([Lang::En, Lang::Ja, Lang::Tw].iter().all(|&l| !says[l as usize].is_empty()), "{} {:?}", e.version, says[0]);
                }
            }
        }
        // newest first, each older than the one above
        assert!(log.windows(2).all(|w| newer(&w[0].version, &w[1].version)));
        assert!(!newer(env!("CARGO_PKG_VERSION"), &log[0].version), "Cargo.toml is newer than the log: add its release");
    }
}
