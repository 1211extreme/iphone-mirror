#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}

#[derive(Clone, Debug)]
pub struct CodecInfo {
    pub codec: Codec,
    pub description: Vec<u8>,
    pub display: Option<(u32, u32)>,
}
