use std::sync::atomic::AtomicU32;

#[derive(Default)]
pub struct Stats {
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub errors: AtomicU32,
}
