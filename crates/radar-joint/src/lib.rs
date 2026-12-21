//! J04 original experts + D19. Call warm_up on a blocking worker.
//! Open a fresh Session for each battle and viewpoint. Do not replay past prefixes.
mod prefix;
pub use prefix::Session;
pub use radar_model_sys::{
    damage::DamageSnapshot,
    joint::{Prediction, Start, Update, VERSION},
    LIB_ID, LINKED_EXTERNAL,
};
pub fn warm_up() -> bool {
    radar_model_sys::Feed::new().is_some_and(|mut f| f.joint_ready())
}
