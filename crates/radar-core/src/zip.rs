//! in one pass and read back through the central directory. Written here rather than taken from a crate: flate2 is
//! already in for the replays, and the container itself is three kinds of record.
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};

use anyhow::{anyhow, bail, Result};
use flate2::{read::DeflateDecoder, write::DeflateEncoder, Compression, Crc};

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const FLAG_ENCRYPTED: u16 = 0x0001;
const FLAG_UTF8: u16 = 0x0800;
const METHOD_STORE: u16 = 0;
const METHOD_DEFLATE: u16 = 8;
const VERSION: u16 = 20;
/// The largest entry `Archive::read` inflates; a backup's biggest file and the update's exe are far below it.
const MAX_ENTRY: u64 = 256 << 20;

struct CentralEntry {
    name: String,
    method: u16,
    crc: u32,
    comp_size: u32,
    uncomp_size: u32,
    local_offset: u32,
}

/// Writes a zip archive to `out`, entry by entry. No Seek needed.
pub struct Writer<W: Write> {
    out: W,
    dos_time: u16,
    dos_date: u16,
    offset: u64,
    entries: Vec<CentralEntry>,
}

impl<W: Write> Writer<W> {
    /// `at` = [year, month, day, hour, minute, second] local time, stamped on every entry (MS-DOS date/time).
    pub fn new(out: W, at: [u16; 6]) -> Self {
        let (dos_time, dos_date) = dos_datetime(at);
        Self { out, dos_time, dos_date, offset: 0, entries: Vec::new() }
    }

    /// Adds one file. `name` uses '/' separators and is UTF-8 (general purpose flag bit 11 set).
    /// Deflate (method 8) unless that is not smaller than the data, then stored (method 0). An empty file is stored.
    pub fn add(&mut self, name: &str, data: &[u8]) -> Result<()> {
        // shortcut: no zip64, an archive past 4 GB or 65,534 entries is refused; add zip64 records if backups ever get there
        // (65,535 in the end record is zip64's mark, which `Archive::open` refuses)
        if self.entries.len() >= u16::MAX as usize - 1 || name.len() > u16::MAX as usize {
            bail!("备份太大，zip 装不下");
        }
        let uncomp_size = checked_u32(data.len() as u64)?;
        let local_offset = checked_u32(self.offset)?;
        let crc = crc32(data);
        let compressed = if data.is_empty() {
            None
        } else {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(data)?;
            let buf = enc.finish()?;
            (buf.len() < data.len()).then_some(buf)
        };
        let (method, payload): (u16, &[u8]) = match &compressed {
            Some(buf) => (METHOD_DEFLATE, buf.as_slice()),
            None => (METHOD_STORE, data),
        };
        let comp_size = checked_u32(payload.len() as u64)?;
        let next_offset = self.offset + 30 + name.len() as u64 + u64::from(comp_size);
        let _ = checked_u32(next_offset)?;

        let mut hdr = [0u8; 30];
        hdr[0..4].copy_from_slice(&LOCAL_SIG.to_le_bytes());
        hdr[4..6].copy_from_slice(&VERSION.to_le_bytes());
        hdr[6..8].copy_from_slice(&FLAG_UTF8.to_le_bytes());
        hdr[8..10].copy_from_slice(&method.to_le_bytes());
        hdr[10..12].copy_from_slice(&self.dos_time.to_le_bytes());
        hdr[12..14].copy_from_slice(&self.dos_date.to_le_bytes());
        hdr[14..18].copy_from_slice(&crc.to_le_bytes());
        hdr[18..22].copy_from_slice(&comp_size.to_le_bytes());
        hdr[22..26].copy_from_slice(&uncomp_size.to_le_bytes());
        hdr[26..28].copy_from_slice(&(name.len() as u16).to_le_bytes());
        self.out.write_all(&hdr)?;
        self.out.write_all(name.as_bytes())?;
        self.out.write_all(payload)?;
        self.offset = next_offset;
        self.entries.push(CentralEntry { name: name.to_string(), method, crc, comp_size, uncomp_size, local_offset });
        Ok(())
    }

    /// Writes the central directory and the end record; returns `out`.
    pub fn finish(mut self) -> Result<W> {
        let cd_offset = checked_u32(self.offset)?;
        let count = u16::try_from(self.entries.len()).map_err(|_| anyhow!("备份太大，zip 装不下"))?;
        let mut cd_bytes = 0u64;
        for e in &self.entries {
            let mut hdr = [0u8; 46];
            hdr[0..4].copy_from_slice(&CENTRAL_SIG.to_le_bytes());
            hdr[4..6].copy_from_slice(&VERSION.to_le_bytes());
            hdr[6..8].copy_from_slice(&VERSION.to_le_bytes());
            hdr[8..10].copy_from_slice(&FLAG_UTF8.to_le_bytes());
            hdr[10..12].copy_from_slice(&e.method.to_le_bytes());
            hdr[12..14].copy_from_slice(&self.dos_time.to_le_bytes());
            hdr[14..16].copy_from_slice(&self.dos_date.to_le_bytes());
            hdr[16..20].copy_from_slice(&e.crc.to_le_bytes());
            hdr[20..24].copy_from_slice(&e.comp_size.to_le_bytes());
            hdr[24..28].copy_from_slice(&e.uncomp_size.to_le_bytes());
            hdr[28..30].copy_from_slice(&(e.name.len() as u16).to_le_bytes());
            hdr[42..46].copy_from_slice(&e.local_offset.to_le_bytes());
            self.out.write_all(&hdr)?;
            self.out.write_all(e.name.as_bytes())?;
            cd_bytes += 46 + e.name.len() as u64;
        }
        let cd_size = checked_u32(cd_bytes)?;
        let mut eocd = [0u8; 22];
        eocd[0..4].copy_from_slice(&EOCD_SIG.to_le_bytes());
        eocd[8..10].copy_from_slice(&count.to_le_bytes());
        eocd[10..12].copy_from_slice(&count.to_le_bytes());
        eocd[12..16].copy_from_slice(&cd_size.to_le_bytes());
        eocd[16..20].copy_from_slice(&cd_offset.to_le_bytes());
        self.out.write_all(&eocd)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

#[derive(Clone)]
struct Entry {
    name: String,
    flags: u16,
    method: u16,
    crc: u32,
    comp_size: u32,
    uncomp_size: u32,
    local_offset: u32,
}

/// Reads a zip archive through its central directory.
pub struct Archive<R: Read + Seek> {
    file: R,
    file_len: u64,
    entries: Vec<Entry>,
}

impl<R: Read + Seek> Archive<R> {
    pub fn open(mut file: R) -> Result<Self> {
        let file_len = file.seek(SeekFrom::End(0))?;
        if file_len < 22 {
            bail!("not a zip archive: file too short");
        }
        let tail_len = file_len.min(22 + u64::from(u16::MAX)) as usize;
        let tail_start = file_len - tail_len as u64;
        file.seek(SeekFrom::Start(tail_start))?;
        let mut tail = vec![0u8; tail_len];
        file.read_exact(&mut tail)?;

        let eocd_pos = (0..=tail_len - 22)
            .rev()
            .find(|&p| u32_le(&tail[p..p + 4]) == EOCD_SIG && p + 22 + usize::from(u16_le(&tail[p + 20..p + 22])) == tail_len)
            .ok_or_else(|| anyhow!("missing zip end-of-central-directory record"))?;
        let eocd = &tail[eocd_pos..eocd_pos + 22];
        let (disk, cd_disk) = (u16_le(&eocd[4..6]), u16_le(&eocd[6..8]));
        let (disk_entries, total_entries) = (u16_le(&eocd[8..10]), u16_le(&eocd[10..12]));
        let (cd_size, cd_offset) = (u32_le(&eocd[12..16]), u32_le(&eocd[16..20]));
        if [disk, cd_disk, disk_entries, total_entries].contains(&u16::MAX) || cd_size == u32::MAX || cd_offset == u32::MAX {
            bail!("zip64 archives are not supported");
        }
        if disk != 0 || cd_disk != 0 || disk_entries != total_entries {
            bail!("multi-disk zip archives are not supported");
        }
        let eocd_offset = tail_start + eocd_pos as u64;
        if u64::from(cd_offset) + u64::from(cd_size) > eocd_offset {
            bail!("central directory exceeds archive bounds");
        }

        file.seek(SeekFrom::Start(u64::from(cd_offset)))?;
        let mut cd = vec![0u8; cd_size as usize];
        file.read_exact(&mut cd)?;

        // no more entries than the directory has room for: a forged count does not reserve memory (Gemini review
        // 2026-12-18, a zip from an untrusted mirror)
        if usize::from(total_entries) * 46 > cd.len() {
            bail!("truncated central directory");
        }
        let mut entries = Vec::with_capacity(usize::from(total_entries));
        let mut offsets = HashSet::with_capacity(usize::from(total_entries));
        let mut cur = 0usize;
        for _ in 0..total_entries {
            if cur + 46 > cd.len() {
                bail!("truncated central directory");
            }
            let h = &cd[cur..cur + 46];
            if u32_le(&h[0..4]) != CENTRAL_SIG {
                bail!("invalid central directory header signature");
            }
            let (flags, method, crc) = (u16_le(&h[8..10]), u16_le(&h[10..12]), u32_le(&h[16..20]));
            let (comp_size, uncomp_size, local_offset) = (u32_le(&h[20..24]), u32_le(&h[24..28]), u32_le(&h[42..46]));
            if [comp_size, uncomp_size, local_offset].contains(&u32::MAX) {
                bail!("zip64 entry fields are not supported");
            }
            if !offsets.insert(local_offset) {
                bail!("zip entries share a local header");
            }
            let name_len = usize::from(u16_le(&h[28..30]));
            let extra_len = usize::from(u16_le(&h[30..32]));
            let comment_len = usize::from(u16_le(&h[32..34]));
            let next = cur + 46 + name_len + extra_len + comment_len;
            if next > cd.len() {
                bail!("truncated central directory entry");
            }
            let name = String::from_utf8_lossy(&cd[cur + 46..cur + 46 + name_len]).into_owned();
            cur = next;
            if !name.ends_with('/') {
                entries.push(Entry { name, flags, method, crc, comp_size, uncomp_size, local_offset });
            }
        }
        Ok(Self { file, file_len, entries })
    }

    /// Entry names in archive order (directory entries, i.e. names ending in '/', left out).
    pub fn names(&self) -> Vec<String> {
        self.entries.iter().map(|e| e.name.clone()).collect()
    }

    /// The uncompressed size the directory declares for `name`, None when there is no such entry.
    pub fn size(&self, name: &str) -> Option<u64> {
        self.entries.iter().find(|e| e.name == name).map(|e| u64::from(e.uncomp_size))
    }

    /// The content of entry `name`, CRC-32 checked.
    pub fn read(&mut self, name: &str) -> Result<Vec<u8>> {
        let e = self.entries.iter().find(|e| e.name == name).cloned().ok_or_else(|| anyhow!("missing zip entry: {name}"))?;
        if e.flags & FLAG_ENCRYPTED != 0 {
            bail!("encrypted zip entries are not supported: {name}");
        }
        // a few-MB zip bomb may declare up to 4 GiB: refuse before inflating rather than allocate it
        if u64::from(e.uncomp_size) > MAX_ENTRY {
            bail!("zip entry too large: {name}");
        }
        self.file.seek(SeekFrom::Start(u64::from(e.local_offset)))?;
        let mut lh = [0u8; 30];
        self.file.read_exact(&mut lh)?;
        if u32_le(&lh[0..4]) != LOCAL_SIG {
            bail!("invalid local file header signature");
        }
        let name_len = usize::from(u16_le(&lh[26..28]));
        let extra_len = u64::from(u16_le(&lh[28..30]));
        let data_start = u64::from(e.local_offset) + 30 + name_len as u64 + extra_len;
        if data_start.checked_add(u64::from(e.comp_size)).is_none_or(|end| end > self.file_len) {
            bail!("zip entry data exceeds file length: {name}");
        }
        let mut local_name = vec![0u8; name_len];
        self.file.read_exact(&mut local_name)?;
        if String::from_utf8_lossy(&local_name) != e.name {
            bail!("zip local header name mismatch: {name}");
        }
        self.file.seek(SeekFrom::Start(data_start))?;
        let mut comp = vec![0u8; e.comp_size as usize];
        self.file.read_exact(&mut comp)?;

        let out = match e.method {
            METHOD_STORE => comp,
            METHOD_DEFLATE => {
                let limit = u64::from(e.uncomp_size);
                // Cap inflated bytes at declared + 1 so hostile zips cannot trigger unbounded allocation.
                let mut out = Vec::new();
                DeflateDecoder::new(&comp[..]).take(limit + 1).read_to_end(&mut out)?;
                if out.len() as u64 > limit {
                    bail!("zip entry inflates past declared size: {name}");
                }
                out
            }
            other => bail!("unsupported zip compression method {other}"),
        };
        if out.len() as u64 != u64::from(e.uncomp_size) {
            bail!("zip entry size mismatch: {name}");
        }
        if crc32(&out) != e.crc {
            bail!("zip entry CRC-32 mismatch: {name}");
        }
        Ok(out)
    }
}

fn dos_datetime(at: [u16; 6]) -> (u16, u16) {
    let year = at[0].clamp(1980, 2107) - 1980;
    let (month, day) = (at[1].clamp(1, 12), at[2].clamp(1, 31));
    let (hh, mm, ss) = (at[3].min(23), at[4].min(59), at[5].min(59) / 2);
    ((hh << 11) | (mm << 5) | ss, (year << 9) | (month << 5) | day)
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = Crc::new();
    crc.update(data);
    crc.sum()
}

fn checked_u32(v: u64) -> Result<u32> {
    if v >= u64::from(u32::MAX) {
        bail!("备份太大，zip 装不下");
    }
    Ok(v as u32)
}

fn u16_le(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn u32_le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::process::Command;

    #[test]
    fn round_trip() {
        let big = "{\"msg\":\"战舰世界\"}\n".repeat(200).into_bytes();
        let tiny = b"abc".to_vec();
        let mut w = Writer::new(Vec::new(), [2026, 12, 12, 2, 55, 30]);
        w.add("战绩/海猴通鉴.jsonl", &big).unwrap();
        w.add("empty.txt", &[]).unwrap();
        w.add("live-log/20261212_025530.jsonl", &tiny).unwrap();
        let bytes = w.finish().unwrap();

        let mut ar = Archive::open(Cursor::new(bytes)).unwrap();
        assert_eq!(ar.names(), vec!["战绩/海猴通鉴.jsonl", "empty.txt", "live-log/20261212_025530.jsonl"]);
        assert_eq!(ar.size("战绩/海猴通鉴.jsonl"), Some(big.len() as u64));
        assert_eq!(ar.size("empty.txt"), Some(0));
        assert_eq!(ar.size("live-log/20261212_025530.jsonl"), Some(tiny.len() as u64));
        assert_eq!(ar.size("missing"), None);
        assert_eq!(ar.read("战绩/海猴通鉴.jsonl").unwrap(), big);
        assert_eq!(ar.read("empty.txt").unwrap(), b"");
        assert_eq!(ar.read("live-log/20261212_025530.jsonl").unwrap(), tiny);
        assert!(ar.read("missing").is_err());
    }

    #[test]
    fn corrupt_and_truncated() {
        let mut w = Writer::new(Vec::new(), [2026, 12, 12, 1, 2, 3]);
        w.add("a.txt", b"hello world!").unwrap();
        let bytes = w.finish().unwrap();

        let mut flipped = bytes.clone();
        // Flip a byte inside the stored payload right after the 30-byte local header + 5-byte name.
        flipped[37] ^= 0x55;
        let mut ar = Archive::open(Cursor::new(flipped)).unwrap();
        assert!(ar.read("a.txt").is_err());

        assert!(Archive::open(Cursor::new(&bytes[..bytes.len() - 5])).is_err());

        // an end record alone, claiming 65534 entries in an empty directory: refused before anything is reserved
        let mut forged = b"PK\x05\x06\0\0\0\0".to_vec();
        forged.extend(65534u16.to_le_bytes());
        forged.extend(65534u16.to_le_bytes());
        forged.extend([0u8; 10]);
        let err = Archive::open(Cursor::new(forged)).err().unwrap();
        assert!(err.to_string().contains("truncated central directory"), "{err}");
    }

    #[test]
    fn declared_size_too_small() {
        let data = b"repeat_me_".repeat(100);
        let mut w = Writer::new(Vec::new(), [2026, 12, 12, 0, 0, 0]);
        w.add("big.txt", &data).unwrap();
        let mut bytes = w.finish().unwrap();

        let eocd_off = bytes.len() - 22;
        let cd_off = u32_le(&bytes[eocd_off + 16..eocd_off + 20]) as usize;
        bytes[cd_off + 24..cd_off + 28].copy_from_slice(&10u32.to_le_bytes());

        let mut ar = Archive::open(Cursor::new(bytes)).unwrap();
        assert!(ar.read("big.txt").is_err());
    }

    #[test]
    fn python_interop() {
        if Command::new("python").arg("--version").output().map_or(true, |o| !o.status.success()) {
            return;
        }
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        let rust_zip = dir.join(format!("radar_zip_rust_{pid}.zip"));
        let py_zip = dir.join(format!("radar_zip_py_{pid}.zip"));

        let data = "战绩测试\n".repeat(100).into_bytes();
        let mut w = Writer::new(Vec::new(), [2026, 12, 12, 12, 0, 0]);
        w.add("战绩/海猴通鉴.jsonl", &data).unwrap();
        w.add("empty.txt", &[]).unwrap();
        std::fs::write(&rust_zip, w.finish().unwrap()).unwrap();

        let out = Command::new("python")
            .env("PYTHONIOENCODING", "utf-8")
            .args([
                "-c",
                "import zipfile,sys; z=zipfile.ZipFile(sys.argv[1]); print(z.testzip()); print('|'.join(z.namelist()))",
                &rust_zip.to_string_lossy(),
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8(out.stdout).unwrap();
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.first().copied(), Some("None"));
        assert_eq!(lines.get(1).copied(), Some("战绩/海猴通鉴.jsonl|empty.txt"));

        let py_script = concat!(
            "import zipfile,sys\n",
            "with zipfile.ZipFile(sys.argv[1],'w') as z:\n",
            "    z.writestr('\\u6218\\u7ee9/\\u4e2d\\u6587.txt', ('abc'*100).encode(), zipfile.ZIP_DEFLATED)\n",
            "    z.writestr('stored.txt', b'plain', zipfile.ZIP_STORED)\n",
        );
        let out2 = Command::new("python")
            .args(["-c", py_script, &py_zip.to_string_lossy()])
            .output()
            .unwrap();
        assert!(out2.status.success(), "{}", String::from_utf8_lossy(&out2.stderr));

        let mut ar = Archive::open(std::fs::File::open(&py_zip).unwrap()).unwrap();
        assert_eq!(ar.names(), vec!["战绩/中文.txt", "stored.txt"]);
        assert_eq!(ar.read("战绩/中文.txt").unwrap(), "abc".repeat(100).as_bytes());
        assert_eq!(ar.read("stored.txt").unwrap(), b"plain");

        let _ = std::fs::remove_file(&rust_zip);
        let _ = std::fs::remove_file(&py_zip);
    }
}
