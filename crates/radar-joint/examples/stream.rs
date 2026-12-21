//! Offline integration probe. stdin first line = header, then one packet per line.
//! No replay loading, outcome columns, network or persistent history updates.
use radar_joint::{DamageSnapshot, Session, Start, Update, LIB_ID};
use serde_json::json;
use std::io::{self, BufRead, Write};
fn emit(
    w: &mut impl Write,
    u: Update,
    s: Option<DamageSnapshot>,
    reason: Option<&str>,
) -> io::Result<()> {
    let win: Vec<_> = u
        .predictions
        .iter()
        .map(|p| json!([p.second, p.arrival_ms, p.p]))
        .collect();
    let damage =
        s.map(|d| json!({"second":d.second,"ms":d.observed_ms,"seq":d.seq,"points":d.points}));
    writeln!(
        w,
        "{}",
        json!({"seq":u.sequence,"opening":u.opening,"five":u.five,"credit":u.has_credit,"predictions":win,"damage":damage,"damage_stop":reason,"ended":u.ended})
    )?;
    w.flush()
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 4 {
        return Err("stream <start-utc-seconds> <ASIA|EU|NA|CN|RU> <1|0>".into());
    }
    let mut lines = io::stdin().lock().lines();
    let mut w = io::BufWriter::new(io::stdout().lock());
    let header = lines.next().ok_or("empty stream")??;
    let start = Start {
        start_utc: args[1].parse()?,
        region: args[2].clone(),
        modern: match args[3].as_str() {
            "1" => true,
            "0" => false,
            _ => return Err("invalid schema".into()),
        },
        header,
    };
    let mut session = Session::open(&start).ok_or("start rejected")?;
    eprintln!("radar-joint {LIB_ID}");
    for (i, line) in lines.enumerate() {
        let (u, d) = session.push(i as u64 + 1, line?).ok_or("packet rejected")?;
        let end = u.ended;
        emit(&mut w, u, d, session.reason())?;
        if end {
            return Ok(());
        }
    }
    let reason = session.reason();
    emit(
        &mut w,
        session.finish().ok_or("flush rejected")?,
        None,
        reason,
    )?;
    Ok(())
}
