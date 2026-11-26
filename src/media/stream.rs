use crate::media::api::CodecInfo;
use std::sync::Arc;

#[derive(Debug)]
pub enum Record {
    Frame {
        key: bool,
        data: Arc<Vec<u8>>,
    },
    Config(CodecInfo),
}
