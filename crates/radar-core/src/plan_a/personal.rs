use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

pub use radar_model_sys::{Adapter, Hyper, Personal};

/// The rules the file's battles were learned under; with the module's build it is the file's `learned` (`stamp`).
/// 3 (2026-12-17): only from what the models were given while the battle was played (`history::seats`), and only
/// with the user's own stats among it. 2 looked the players up in the cache afterwards, 1 did so on a new install
const RULES: u32 = 3;

/// What a file must carry as `learned` to be used: these rules and this build of the win module. The file is what
pub fn stamp() -> String {
    format!("{RULES}/{}", radar_model_sys::LIB_ID)
}

/// Battles before `blind` says anything, and the mean p(1 − p) of the model's chances over them from which it does.
/// A model that knows the players spreads its chances (this machine's 80 battles: 0.15; the user's seat alone: 0.21);
/// one that knows nobody says 50% every time (0.246, and 0.247 in the file of 2026-12-16 that read 70% for 46%).
const BLIND_AFTER: u64 = 30;
const BLIND_PQ: f64 = 0.24;

/// it took for the model's error is the user's whole skill. Such a correction is not used (`load`), whatever let
/// it happen. `h0` is the decayed sum of p(1 − p); over the same weights it gives their mean.
pub fn blind(a: &Adapter) -> bool {
    let g = a.hyper.gamma;
    let weights = if g < 1.0 { (1.0 - g.powf(a.n_battles as f64)) / (1.0 - g) } else { a.n_battles as f64 };
    a.n_battles >= BLIND_AFTER && a.h0 / weights >= BLIND_PQ
}

pub fn file(data: &Path, account: i64) -> PathBuf {
    data.join(format!("personal-{account}.json"))
}

/// The account number of `personal-<account>.json`: canonical positive decimal (no sign, no leading zero).
pub fn account_of(file_name: &str) -> Option<u64> {
    let digits = file_name.strip_prefix("personal-")?.strip_suffix(".json")?;
    if digits.is_empty() || digits.len() > 20 || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// What is on disk for the estimates to use, or a fresh pair; a file that does not parse starts afresh too (it is
/// only learned numbers), and one learned blind is left out.
pub fn load(path: &Path, hyper: Hyper) -> Personal {
    match read(path, hyper) {
        Ok(p) if blind(&p.pre) => {
            eprintln!("{} 是在模型不认识玩家时学的（学习时的胜率都在五五开附近），这一局不用个人修正", path.display());
            Personal::new(hyper)
        }
        Ok(p) => p,
        Err(_) => Personal::new(hyper),
    }
}

pub fn parse(bytes: &[u8]) -> Result<Personal> {
    let v: serde_json::Value = serde_json::from_slice(bytes)?;
    if v["learned"].as_str() != Some(&stamp()) {
        bail!("是旧版或别的模型学的");
    }
    Ok(serde_json::from_value(v)?)
}

/// `load` for who writes the file back: a file that is there but cannot be read now (locked by a virus scanner, say)
/// is an error, so that it is not overwritten with a fresh pair.
pub fn read(path: &Path, hyper: Hyper) -> Result<Personal> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(parse(&bytes).unwrap_or_else(|e| {
            eprintln!("{} 用不了，个人修正从头学: {e}", path.display());
            Personal::new(hyper)
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Personal::new(hyper)),
        Err(e) => Err(e.into()),
    }
}

/// Written whole beside and swapped in, so a crash never leaves half a file.
pub fn save(p: &Personal, path: &Path) -> Result<()> {
    let mut v = serde_json::to_value(p)?;
    v["learned"] = stamp().into();
    crate::cache::replace(path, serde_json::to_vec(&v)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_learned_under_older_rules_starts_afresh() {
        let path = std::env::temp_dir().join(format!("potato-radar-personal-rules-{}.json", std::process::id()));
        let mut me = Personal::new(Hyper::default());
        (me.pre.n_battles, me.pre.s0) = (215, 11.97);
        save(&me, &path).unwrap();
        assert_eq!(read(&path, Hyper::default()).unwrap(), me);
        // as a version before 2026-12-16 wrote it: the same numbers without `learned`
        std::fs::write(&path, serde_json::to_vec(&me).unwrap()).unwrap();
        assert_eq!(read(&path, Hyper::default()).unwrap(), Personal::new(Hyper::default()));
        // as another build of the module, or the rules of 2026-12-16, left it
        for learned in [serde_json::json!(2), serde_json::json!(format!("{RULES}/0000000000000000"))] {
            let mut v = serde_json::to_value(&me).unwrap();
            v["learned"] = learned;
            std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
            assert_eq!(read(&path, Hyper::default()).unwrap(), Personal::new(Hyper::default()));
        }
        std::fs::remove_file(&path).unwrap();
    }

    fn after(n: u64, p: f64, won: f64) -> Adapter {
        let mut a = Adapter::new(Hyper { gamma: 0.985, ..Hyper::default() });
        for _ in 0..n {
            (a.s0, a.h0, a.n_battles) = (0.985 * a.s0 + won - p, 0.985 * a.h0 + p * (1.0 - p), a.n_battles + 1);
        }
        a
    }

    #[test]
    fn a_correction_learned_from_a_model_that_knew_nobody_is_not_used() {
        // 2026-12-16, a 65% player on a new install: 215 battles, every one called near 50%
        let blinded = after(215, 0.53, 0.69);
        assert!((blinded.h0 - 15.83).abs() < 0.3 && blind(&blinded));
        // chances as spread as with the user's seat alone known (√(0.25 − 0.21) = 0.2 from 50%), and as few battles as say nothing yet
        assert!(!blind(&after(215, 0.70, 0.72)) && !blind(&after(29, 0.5, 0.69)));
        let path = std::env::temp_dir().join(format!("potato-radar-personal-blind-{}.json", std::process::id()));
        let mut me = Personal::new(blinded.hyper);
        me.pre = blinded;
        save(&me, &path).unwrap();
        // the learner goes on with it (later battles thin the blind ones out), the estimates leave it out
        assert_eq!(read(&path, me.pre.hyper).unwrap(), me);
        assert_eq!(load(&path, me.pre.hyper), Personal::new(me.pre.hyper));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn account_of_requires_canonical_positive_decimal() {
        assert_eq!(account_of("personal-2900000001.json"), Some(2900000001));
        assert_eq!(account_of("personal-1.json"), Some(1));
        assert_eq!(account_of("personal-18446744073709551615.json"), Some(u64::MAX));
        for bad in [
            "personal-+123.json",
            "personal--1.json",
            "personal-000123.json",
            "personal-0.json",
            "personal-.json",
            "personal-18446744073709551616.json",
            "personal-123456789012345678901.json",
            "personal-2900000001.json.tmp",
            "personal-x.json",
        ] {
            assert_eq!(account_of(bad), None, "{bad}");
        }
    }

    #[test]
    fn save_does_not_use_fixed_tmp_name() {
        let dir = std::env::temp_dir().join(format!("potato-radar-personal-tmp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("personal-1.json");
        std::fs::create_dir(dir.join("personal-1.json.tmp")).unwrap();
        let mut me = Personal::new(Hyper::default());
        me.pre.n_battles = 3;
        save(&me, &path).unwrap();
        assert_eq!(read(&path, Hyper::default()).unwrap(), me);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
