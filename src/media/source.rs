use crate::media::api::CodecInfo;
use crate::media::stream::Record;
use std::sync::{Arc, atomic::AtomicBool};

pub trait RecordStream: Send {
    fn next_record(&mut self) -> Option<Record>;
}

pub trait VideoSource: Send {
    fn open(&mut self, stop: Arc<AtomicBool>) -> Option<(CodecInfo, Box<dyn RecordStream>)>;

    fn finished(&self) -> bool {
        false
    }
}
