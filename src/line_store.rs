use crate::types::VlessNode;
use lz4_flex::block::{compress_prepend_size, decompress_into};
use std::io::Write as _;

const CHUNK_LIMIT: usize = 32 * 1024;
const BUFFER_CAPACITY: usize = CHUNK_LIMIT + 1024;

pub struct LineStore {
    chunks: Vec<Vec<u8>>,
    buffer: Vec<u8>,
}

pub struct LineReader {
    chunks: Vec<Vec<u8>>,
    next_chunk_id: usize,
    current_chunk: Vec<u8>,
    cursor: usize,
}

impl LineStore {
    pub fn new() -> Self {
        Self {
            buffer: Vec::with_capacity(BUFFER_CAPACITY),
            chunks: Vec::new(),
        }
    }

    pub fn push_node(&mut self, node: VlessNode) {
        let _unused = writeln!(self.buffer, "{}\t{}\t{}", node.host_ip, node.port, node.url);
        drop(node);

        if self.buffer.len() >= CHUNK_LIMIT {
            self.flush();
        }
    }

    fn flush(&mut self) {
        let compressed = compress_prepend_size(&self.buffer);
        self.chunks.push(compressed);
        self.buffer.clear();
    }

    pub fn into_reader(mut self) -> LineReader {
        if !self.buffer.is_empty() {
            self.flush();
        }

        LineReader {
            chunks: self.chunks,
            next_chunk_id: 0,
            current_chunk: self.buffer,
            cursor: 0,
        }
    }
}

#[expect(clippy::expect_used, clippy::unwrap_in_result)]
impl LineReader {
    fn next_line(&mut self) -> Option<&str> {
        if self.cursor >= self.current_chunk.len() {
            if self.next_chunk_id >= self.chunks.len() {
                return None;
            }
            let compressed = &self
                .chunks
                .get(self.next_chunk_id)
                .expect("bounds already checked");

            let (size_bytes, payload) = compressed
                .split_first_chunk::<4>()
                .expect("chunk header always 4 bytes");

            let uncompressed_len =
                usize::try_from(u32::from_le_bytes(*size_bytes)).expect("u32 fits in usize");

            self.current_chunk.resize(uncompressed_len, 0);

            let _unused = decompress_into(payload, &mut self.current_chunk)
                .expect("chunk is valid lz4 archive");
            self.cursor = 0;
            self.next_chunk_id += 1;
        }

        let rest = self.current_chunk.get(self.cursor..).unwrap_or_default();
        let end_offset = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());

        let data_bytes = rest.get(..end_offset).unwrap_or_default();
        self.cursor += if end_offset < rest.len() {
            end_offset + 1
        } else {
            end_offset
        };

        let data = std::str::from_utf8(data_bytes).expect("LineStore writes valid utf8 string");

        Some(data)
    }
}

#[expect(clippy::expect_used, clippy::unwrap_in_result)]
impl Iterator for LineReader {
    type Item = VlessNode;

    fn next(&mut self) -> Option<Self::Item> {
        let line = self.next_line()?;
        let (ip_str, rest) = line
            .split_once('\t')
            .expect("must be tab between host and port");
        let (port_str, url) = rest
            .split_once('\t')
            .expect("must be tab between port and url");

        let host_ip = ip_str.parse().expect("must be valid ip");
        let port = port_str.parse().expect("must be valid port");

        Some(VlessNode {
            url: url.to_owned(),
            host_ip,
            port,
        })
    }
}
