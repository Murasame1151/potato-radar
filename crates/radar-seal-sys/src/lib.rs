//! everything it gets back, as the types below. The library sees no model and no file, only these.
use core::ffi::c_void;
use core::ptr::NonNull;
use sha2::{Digest, Sha256};

/// Which team a player sailed for, as the battle's first line has it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Side {
    Allies = 0,
    Enemies = 1,
}

/// One player of the battle as the stakes are bound to it.
pub struct Seat<'a> {
    pub side: Side,
    pub player_name: &'a str,
    pub ship_id: &'a str,
}

/// The battle a chain of stakes is bound to: these and nothing else.
pub struct Battle<'a> {
    pub map: &'a str,
    pub started_local_time: &'a str,
    pub seats: Vec<Seat<'a>>,
}

/// What a `Battle` comes to for the library: a SHA-256 of it, so names and ships never cross as text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BattleIdentity(pub [u8; 32]);

impl Battle<'_> {
    pub fn identity(&self) -> BattleIdentity {
        let put = |h: &mut Sha256, b: &[u8]| {
            h.update((b.len() as u64).to_le_bytes());
            h.update(b);
        };
        let mut seats: Vec<(Side, &str, &str)> = self.seats.iter().map(|s| (s.side, s.player_name, s.ship_id)).collect();
        seats.sort_unstable();
        let mut h = Sha256::new();
        put(&mut h, self.map.as_bytes());
        put(&mut h, self.started_local_time.as_bytes());
        for (side, name, ship) in seats {
            h.update([side as u8]);
            put(&mut h, name.as_bytes());
            put(&mut h, ship.as_bytes());
        }
        BattleIdentity(h.finalize().into())
    }
}

/// How the battle's log is being written: following the game live, or from its replay afterwards.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    Live = 1,
    ImportedReplay = 2,
}

/// What the stakes take of one logged frame: the SHA-256 of its line (`radar_core::seal::digest`) and three numbers the
/// line shows.
pub struct LoggedFrame {
    pub line_digest: [u8; 32],
    pub battle_second: Option<i64>,
    pub stage: Option<i64>,
    pub win_chance: Option<f64>,
}

/// A stake, logged with the frame it came from.
pub struct Stake(pub Vec<u8>);

/// The stake logged after the last frame.
pub struct ClosingStake(pub Vec<u8>);

/// The library would not take a frame: the chain is broken and the battle cannot be uploaded.
#[derive(Debug)]
pub struct Refused;

/// A finished battle's log, packed (`radar_core::log_pack::pack`).
pub struct PackedLog<'a>(pub &'a [u8]);

/// A packed log as only the author can open it: what goes to the server, and the only thing that does.
pub struct SealedPack(Vec<u8>);

impl SealedPack {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

const NONE: i64 = i64::MIN;

#[repr(C)]
struct Buf {
    ptr: *mut u8,
    len: usize,
}

extern "C" {
    fn rs_seal(entropy: *const u8, packed_log: *const u8, packed_len: usize, sealed: *mut Buf) -> i32;
    fn rs_stakes_open(entropy: *const u8, battle_identity: *const u8, origin: u8) -> *mut c_void;
    fn rs_stakes_frame(stakes: *mut c_void, line_digest: *const u8, battle_second: i64, stage: i64, win_chance: f64, stake: *mut Buf) -> i32;
    fn rs_stakes_close(stakes: *mut c_void, closing_stake: *mut Buf) -> i32;
    fn rs_stakes_free(stakes: *mut c_void);
    fn rs_free(ptr: *mut u8, len: usize);
}

struct BufGuard(Buf);

impl Drop for BufGuard {
    fn drop(&mut self) {
        if !self.0.ptr.is_null() {
            // SAFETY: `self.0` was allocated by the library and is freed exactly once here.
            unsafe { rs_free(self.0.ptr, self.0.len) };
        }
    }
}

/// The library has no randomness of its own: 64 fresh bytes for each seal and each chain.
fn entropy() -> Option<[u8; 64]> {
    let mut e = [0u8; 64];
    getrandom::getrandom(&mut e).ok()?;
    Some(e)
}

/// The bytes the library wrote into `out`, if it said it was done.
fn taken(status: i32, out: Buf) -> Option<Vec<u8>> {
    let guard = BufGuard(out);
    if status != 0 {
        return None;
    }
    if guard.0.ptr.is_null() || guard.0.len == 0 {
        return Some(Vec::new());
    }
    if guard.0.len > isize::MAX as usize {
        return None;
    }
    // SAFETY: `status == 0` guarantees the library initialized `len` bytes at `ptr` and does not touch them until `rs_free`.
    Some(unsafe { core::slice::from_raw_parts(guard.0.ptr, guard.0.len) }.to_vec())
}

/// None when this build cannot seal (no key in the library) or the system gave no randomness.
pub fn seal(pack: PackedLog) -> Option<SealedPack> {
    let entropy = entropy()?;
    let mut out = Buf { ptr: core::ptr::null_mut(), len: 0 };
    // SAFETY: `entropy` is 64 bytes, `pack` is read only for the call, `out` is written by it.
    let status = unsafe { rs_seal(entropy.as_ptr(), pack.0.as_ptr(), pack.0.len(), &mut out) };
    taken(status, out).map(SealedPack)
}

/// One battle's chain of stakes, from before its first frame to after its last.
pub struct Stakes(NonNull<c_void>);

// SAFETY: the chain is plain data in the library, used by one thread at a time through `&mut`
unsafe impl Send for Stakes {}

impl Stakes {
    /// None when this build cannot seal or the system gave no randomness.
    pub fn open(battle: BattleIdentity, origin: Origin) -> Option<Self> {
        let entropy = entropy()?;
        NonNull::new(unsafe { rs_stakes_open(entropy.as_ptr(), battle.0.as_ptr(), origin as u8) }).map(Self)
    }

    /// A stake to log with this frame's line, or None when none is due.
    pub fn frame(&mut self, frame: &LoggedFrame) -> Result<Option<Stake>, Refused> {
        let mut out = Buf { ptr: core::ptr::null_mut(), len: 0 };
        let (sec, stage, chance) = (frame.battle_second.unwrap_or(NONE), frame.stage.unwrap_or(NONE), frame.win_chance.unwrap_or(f64::NAN));
        let status = unsafe { rs_stakes_frame(self.0.as_ptr(), frame.line_digest.as_ptr(), sec, stage, chance, &mut out) };
        let stake = taken(status, out).ok_or(Refused)?;
        Ok((!stake.is_empty()).then_some(Stake(stake)))
    }

    pub fn close(self) -> Result<ClosingStake, Refused> {
        let mut out = Buf { ptr: core::ptr::null_mut(), len: 0 };
        let status = unsafe { rs_stakes_close(self.0.as_ptr(), &mut out) };
        taken(status, out).map(ClosingStake).ok_or(Refused)
    }
}

impl Drop for Stakes {
    fn drop(&mut self) {
        unsafe { rs_stakes_free(self.0.as_ptr()) }
    }
}
