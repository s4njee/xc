use std::io::Read;

pub fn decoder<R: Read>(reader: R) -> ::lz4_flex::frame::FrameDecoder<R> {
    ::lz4_flex::frame::FrameDecoder::new(reader)
}
