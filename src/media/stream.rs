use crate::media::api::CodecInfo;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Debug)]
pub enum Record {
    Frame {
        key: bool,
        data: Arc<Vec<u8>>,
        received: Instant,
    },
    Config(CodecInfo),
}
