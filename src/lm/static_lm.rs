//! Bigram + unigram in delta-encoded compressed sparse row (CSR) format

use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufReader, Read, Write},
    ops::Neg,
    path::Path,
    sync::Arc,
};

use log::error;
use scoped_error::{bail, expect_error, impl_context_error};

use crate::{
    bare::{BareDecoder, BareEncoder},
    dictionary::{WordId, WordOrig},
};

/// Controls how column indexes are stored in memory after loading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadMode {
    /// Decode all varints at load time into a flat `u32` array.
    /// Enables O(log n) binary search per row.
    /// Uses 4 times more memory for the column index, but lookups are fast.
    Eager,

    /// Keep the raw LEB128 varint blob and decode per-row on `get()`.
    /// Minimal memory footprint, but slower per lookup. Usually fast enough
    /// for interactive use.
    Lazy,
}

fn encode_varint(mut value: u32, buf: &mut Vec<u8>) {
    while value >= 0x80 {
        buf.push((value as u8) | 0x80);
        value >>= 7;
    }
    buf.push(value as u8);
}

/// Decode a varint starting at `offset` in `data`.
/// Returns `(decoded_value, bytes_consumed)`.
///
/// # Panics
/// Panics if the varint is truncated (runs past the end of `data`),
/// starts beyond the end of `data`, or overflows `u32`.
fn decode_varint(data: &[u8], offset: usize) -> (u32, usize) {
    let mut result: u32 = 0;
    let mut shift: u32 = 0;
    let mut pos = offset;
    loop {
        let byte = *data
            .get(pos)
            .unwrap_or_else(|| panic!("varint at offset {offset} is truncated"));
        pos += 1;

        if shift == 28 {
            // Final (5th) byte: only the low 4 bits fit in a u32.
            assert!(byte <= 0x0F, "varint at offset {offset} overflows u32");
            result |= (byte as u32) << 28;
            return (result, pos - offset);
        }

        result |= ((byte & 0x7F) as u32) << shift;

        if byte & 0x80 == 0 {
            return (result, pos - offset);
        }
        shift += 7;
    }
}

/// Static bigram and unigram model stored in a compact CSR format.
///
/// Column indexes are delta-encoded within each row and stored as LEB128
/// varints on disk. At load time, the caller can choose between:
///
/// - **Eager mode**: decode all varints into a flat `u32` array for O(log n)
///   binary search per row. Best for high-throughput lookups (training).
/// - **Lazy mode**: keep the raw varint blob and decode per-row on `get()`.
///   Best for memory-constrained or interactive use.
#[derive(Clone, Debug)]
pub struct StaticLm {
    inner: Arc<StaticLmInner>,
}

#[derive(Debug)]
struct StaticLmInner {
    unigram_cb: Codebook,
    bigram_cb: Codebook,

    /// Quantized unigram log-probabilities
    unigrams: Box<[u8]>,

    /// Cumulative entry counts: row_index[i+1] - row_index[i] = nnz in row i.
    row_index: Box<[u32]>,

    /// Quantized log-probabilities, one per entry.
    values: Box<[u8]>,

    /// Column storage - either decoded or raw varints depending on load mode.
    cols: ColStorage,
}

#[derive(Debug)]
enum ColStorage {
    /// Decoded absolute column IDs as a flat `u32` array.
    /// Enables O(log n) binary search per row.
    Decoded(Box<[u32]>),

    /// Raw LEB128 varint blob + byte offset table for per-row decoding.
    Varint {
        /// Byte offsets into `col_deltas` for each row boundary.
        row_byte_offsets: Box<[u32]>,
        /// LEB128-encoded column deltas (first entry per row is absolute column).
        col_deltas: Box<[u8]>,
    },
}

impl StaticLm {
    /// Creates an empty StaticLm.
    pub fn new() -> StaticLm {
        StaticLm {
            inner: Arc::new(StaticLmInner {
                unigram_cb: Codebook::uniform_default(UNIGRAM_LEVELS),
                bigram_cb: Codebook::uniform_default(BIGRAM_LEVELS),
                unigrams: Box::new([]),
                row_index: Box::new([]),
                values: Box::new([]),
                cols: ColStorage::Decoded(Box::new([])),
            }),
        }
    }

    /// Reads a StaticLm from file.
    pub fn open<P: AsRef<Path>>(path: P, mode: LoadMode) -> Result<StaticLm, StaticLmError> {
        expect_error("Failed to open static language model", || {
            let reader = BufReader::new(File::open(path)?);
            Ok(Self::from_reader(reader, mode)?)
        })
    }

    /// Reads a StaticLm from an input IO stream.
    pub fn from_reader<R>(reader: R, mode: LoadMode) -> Result<StaticLm, StaticLmError>
    where
        R: Read,
    {
        expect_error("Failed to read static language model", || {
            let mut decoder = BareDecoder::new(reader);

            let magic = decoder.read_data_exact(4)?;
            if magic != b"CHLM" {
                bail!("Unknown file format");
            }

            let version = decoder.read_uint()?;
            if version != 0 {
                bail!("Incompatible file format: {version}, expected: 0");
            }

            let num_unigrams = decoder.read_u32()?;
            let num_rows = decoder.read_u32()?;
            let num_values = decoder.read_u64()?;
            let col_deltas_len = decoder.read_u64()?;

            let unigram_cb_len = decoder.read_uint()?;
            let mut points = Vec::with_capacity(unigram_cb_len as usize);
            for _ in 0..unigram_cb_len {
                points.push(decoder.read_f64()?);
            }
            let unigram_cb = Codebook::from(points);

            let bigram_cb_len = decoder.read_uint()?;
            let mut points = Vec::with_capacity(bigram_cb_len as usize);
            for _ in 0..bigram_cb_len {
                points.push(decoder.read_f64()?);
            }
            let bigram_cb = Codebook::from(points);

            let num_extensions = decoder.read_uint()?;
            // Ignore all unknown extensions
            for _ in 0..num_extensions {
                let tag = decoder.read_tag()?;
                if tag.is_critical() {
                    error!("Unknown critical extension tag {tag}");
                }
                let _data = decoder.skip_data()?;
            }

            let unigrams: Box<[u8]> = decoder
                .read_data_exact(num_unigrams as usize)?
                .into_boxed_slice();

            let row_index: Box<[u32]> = decoder
                .read_list_u32_exact((num_rows + 1) as usize)?
                .into_boxed_slice();

            let row_byte_offsets: Box<[u32]> = decoder
                .read_list_u32_exact((num_rows + 1) as usize)?
                .into_boxed_slice();

            let col_deltas = decoder
                .read_data_exact(col_deltas_len as usize)?
                .into_boxed_slice();

            let packed_values = decoder
                .read_data_exact((num_values as usize + 1) / 2)?
                .into_boxed_slice();

            // Unpack
            let mut values = Vec::with_capacity(num_values as usize);
            for byte in packed_values.into_iter() {
                values.push(byte >> 4);
                if values.len() < num_values as usize {
                    values.push(byte & 0x0F);
                }
            }
            let values: Box<[u8]> = values.into_boxed_slice();

            // Build column storage based on load mode
            let cols = match mode {
                LoadMode::Eager => {
                    let decoded = decode_all_columns(
                        &row_index,
                        &row_byte_offsets,
                        &col_deltas,
                        num_rows,
                        num_values,
                    );
                    ColStorage::Decoded(decoded.into_boxed_slice())
                }
                LoadMode::Lazy => ColStorage::Varint {
                    row_byte_offsets,
                    col_deltas,
                },
            };

            Ok(StaticLm {
                inner: Arc::new(StaticLmInner {
                    unigram_cb,
                    bigram_cb,
                    unigrams,
                    row_index,
                    values,
                    cols,
                }),
            })
        })
    }

    fn get(&self, row: u32, col: u32) -> Option<f64> {
        match &self.inner.cols {
            ColStorage::Decoded(decoded) => self.get_eager(row, col, decoded),
            ColStorage::Varint {
                row_byte_offsets,
                col_deltas,
            } => self.get_lazy(row, col, row_byte_offsets, col_deltas),
        }
    }

    const USER_FLOOR: f64 = -4.5;
    const UNIGRAM_FLOOR: f64 = -10.0;

    /// Gets the unigram log10 probability from the language model.
    pub fn unigram(&self, wid: WordId) -> f64 {
        let raw = self
            .inner
            .unigrams
            .get(wid.0 as usize)
            .map(|&q| self.inner.unigram_cb.unquantize(q))
            .unwrap_or(f64::NEG_INFINITY);
        let floor = if matches!(wid.orig(), WordOrig::Runtime) {
            // This word is not in the default word list but exists
            // via user history or dictionary. This gives it a reasonable
            // starting point.
            Self::USER_FLOOR
        } else {
            // This word is in the default word list but not in the language
            // model. Fallback to floor value and let's user boost it manually.
            Self::UNIGRAM_FLOOR
        };
        raw.max(floor)
    }

    /// Gets the bigram log10 probability from the language model.
    pub fn bigram(&self, wid1: WordId, wid2: WordId) -> f64 {
        if !(matches!(wid1.orig(), WordOrig::Static) && matches!(wid2.orig(), WordOrig::Static)) {
            return f64::NEG_INFINITY;
        }
        self.get(wid1.0, wid2.0).unwrap_or(f64::NEG_INFINITY)
    }

    /// Eager lookup: binary search on decoded `&[u32]` columns.
    fn get_eager(&self, row: u32, col: u32, decoded: &[u32]) -> Option<f64> {
        let row_start = *self.inner.row_index.get(row as usize)? as usize;
        let row_end = *self.inner.row_index.get(row as usize + 1)? as usize;

        let cols = &decoded[row_start..row_end];
        let vals = &self.inner.values[row_start..row_end];

        cols.binary_search(&col)
            .ok()
            .map(|pos| vals[pos])
            .map(|q| self.inner.bigram_cb.unquantize(q))
    }

    /// Lazy lookup: decode varints sequentially within the row.
    fn get_lazy(
        &self,
        row: u32,
        col: u32,
        row_byte_offsets: &[u32],
        col_deltas: &[u8],
    ) -> Option<f64> {
        let entry_start = *self.inner.row_index.get(row as usize)? as usize;
        let entry_end = *self.inner.row_index.get(row as usize + 1)? as usize;
        if entry_start == entry_end {
            return None;
        }

        let byte_start = *row_byte_offsets.get(row as usize)? as usize;
        let byte_end = *row_byte_offsets.get(row as usize + 1)? as usize;

        let mut offset = byte_start;
        let mut abs_col: u32 = 0;
        let mut entry_idx = entry_start;

        while offset < byte_end && entry_idx < entry_end {
            let (delta, consumed) = decode_varint(col_deltas, offset);
            abs_col = abs_col.wrapping_add(delta);
            offset += consumed;

            if abs_col == col {
                return Some(
                    self.inner
                        .bigram_cb
                        .unquantize(self.inner.values[entry_idx]),
                );
            }
            // Since columns are sorted, we can stop early
            if abs_col > col {
                return None;
            }

            entry_idx += 1;
        }

        None
    }
}

/// Decode all column deltas into absolute column IDs.
///
/// Uses `row_byte_offsets` to detect row boundaries (where the delta
/// accumulator resets) and `row_index` to know how many entries each row has.
fn decode_all_columns(
    row_index: &[u32],
    row_byte_offsets: &[u32],
    col_deltas: &[u8],
    num_rows: u32,
    num_values: u64,
) -> Vec<u32> {
    let mut result: Vec<u32> = Vec::with_capacity(num_values as usize);
    let mut byte_pos: usize = 0;

    for row in 0..num_rows as usize {
        let entry_start = row_index[row] as usize;
        let entry_end = row_index[row + 1] as usize;
        let row_byte_start = row_byte_offsets[row] as usize;
        let row_byte_end = row_byte_offsets[row + 1] as usize;

        debug_assert_eq!(byte_pos, row_byte_start);

        let mut abs_col: u32 = 0;
        for _ in entry_start..entry_end {
            let (delta, consumed) = decode_varint(col_deltas, byte_pos);
            abs_col = abs_col.wrapping_add(delta);
            result.push(abs_col);
            byte_pos += consumed;
        }

        debug_assert_eq!(byte_pos, row_byte_end);
    }

    result
}

/// Builds collected unigrams and bigrams to a compact CSR format.
#[derive(Debug)]
pub struct StaticLmCompiler {
    unigrams: Vec<f64>,
    matrix: BTreeMap<(WordId, WordId), f64>,
    rows: u32,
    bigram_len: u64,
}

impl StaticLmCompiler {
    /// Initializes a new compiler.
    pub fn new() -> StaticLmCompiler {
        StaticLmCompiler {
            unigrams: Vec::new(),
            matrix: BTreeMap::new(),
            rows: 0,
            bigram_len: 0,
        }
    }

    /// Reserves the buffer for `size` unigrams.
    pub fn reserve_unigrams(&mut self, size: usize) {
        self.unigrams = vec![f64::NEG_INFINITY; size];
    }

    /// Inserts unigram entry.
    pub fn insert_unigram(&mut self, wid: WordId, value: f64) {
        if wid.0 as usize >= self.unigrams.len() {
            eprintln!("unigram word id too large: {wid:x?}");
            return;
        }
        self.unigrams[wid.0 as usize] = value;
    }

    /// Inserts bigram entry.
    pub fn insert_bigram(&mut self, row: WordId, col: WordId, value: f64) {
        if row.orig() == WordOrig::Reserved || col.orig() == WordOrig::Reserved {
            eprintln!("bigram contains reserved word id: {row:x?},{col:x?}");
            return;
        }
        if self.matrix.contains_key(&(row, col)) {
            eprintln!("Multiple entries for ({}, {})", row, col);
            return;
        }
        self.matrix.insert((row, col), value);
        self.rows = self.rows.max(row.0 + 1);
        self.bigram_len += 1;
    }

    /// Converts the model to binary format and writes to an IO stream.
    pub fn to_writer<W>(&self, writer: W) -> Result<(), StaticLmError>
    where
        W: Write,
    {
        expect_error("Failed to serialize StaticLm", || {
            let mut encoder = BareEncoder::new(writer);

            let unigram_cb = Codebook::build(self.unigrams.iter().copied(), UNIGRAM_LEVELS);
            let bigram_cb = Codebook::build(self.matrix.values().copied(), BIGRAM_LEVELS);

            let q_unigrams: Vec<u8> = self
                .unigrams
                .iter()
                .map(|&log10_prob| unigram_cb.quantize(log10_prob))
                .collect();
            let q_matrix: BTreeMap<(u32, u32), u8> = self
                .matrix
                .iter()
                .map(|(&(w1, w2), &log10_prob)| {
                    let quantized = bigram_cb.quantize(log10_prob);
                    ((w1.0, w2.0), quantized)
                })
                .collect();

            // Build CSR arrays in a single pass.
            // Within each row, columns are ascending, so deltas are non-negative.

            let mut row_ptr = vec![0u32; (self.rows + 1) as usize];
            let mut row_byte_offsets = vec![0u32; (self.rows + 1) as usize];
            let mut col_deltas_buf: Vec<u8> = Vec::new();
            let mut values_buf: Vec<u8> = Vec::new();

            let mut entry_count: u32 = 0;
            let mut current_row: u32 = 0;
            let mut prev_col: Option<u32> = None;

            for (&(row, col), &val) in q_matrix.iter() {
                // Advance past any empty rows
                while current_row < row {
                    row_ptr[current_row as usize + 1] = entry_count;
                    row_byte_offsets[current_row as usize + 1] = col_deltas_buf.len() as u32;
                    current_row += 1;
                    prev_col = None;
                }

                // Delta-encode the column
                let delta = match prev_col {
                    None => col,              // first entry: absolute column
                    Some(prev) => col - prev, // subsequent: delta from previous
                };
                encode_varint(delta, &mut col_deltas_buf);
                values_buf.push(val);

                prev_col = Some(col);
                entry_count += 1;
            }

            // Fill remaining empty rows
            while current_row < self.rows {
                row_ptr[current_row as usize + 1] = entry_count;
                row_byte_offsets[current_row as usize + 1] = col_deltas_buf.len() as u32;
                current_row += 1;
            }
            row_byte_offsets[self.rows as usize] = col_deltas_buf.len() as u32;

            let packed_values: Vec<u8> = values_buf
                .chunks(2)
                .map(|c| (c[0] << 4) | (*c.get(1).unwrap_or(&0) & 0x0F))
                .collect();

            // Magic
            encoder.write_data_exact(b"CHLM")?;
            // Version 0
            encoder.write_uint(0)?;
            // num_unigrams
            encoder.write_u32(self.unigrams.len() as u32)?;
            // num_rows
            encoder.write_u32(self.rows)?;
            // num_values
            encoder.write_u64(entry_count as u64)?;
            // col_deltas byte length
            encoder.write_u64(col_deltas_buf.len() as u64)?;
            // unigram codebook
            let cb = unigram_cb.to_vec();
            encoder.write_uint(cb.len() as u64)?;
            for c in cb {
                encoder.write_f64(c)?;
            }
            // bigram codebook
            let cb = bigram_cb.to_vec();
            encoder.write_uint(cb.len() as u64)?;
            for c in cb {
                encoder.write_f64(c)?;
            }
            // Write extensions
            encoder.write_uint(0)?;

            // unigrams
            for uni in q_unigrams {
                encoder.write_u8(uni)?;
            }

            // row_index (cumulative entry counts)
            for &ptr in &row_ptr {
                encoder.write_u32(ptr)?;
            }
            // row_byte_offsets
            for &off in &row_byte_offsets {
                encoder.write_u32(off)?;
            }
            // col_deltas (varint stream)
            encoder.write_data_exact(&col_deltas_buf)?;
            // values
            encoder.write_data_exact(&packed_values)?;

            Ok(())
        })
    }
}

#[derive(Debug, Clone)]
struct Codebook {
    points: Vec<f64>,
}

// (-UNIGRAM_FLOOR as f64).log10(), the floor
const MAX_LOGLOG: f64 = 1.30103;
// log10(0.5), the useful top
const MIN_LOGLOG: f64 = -0.30103;

const BIGRAM_LEVELS: usize = 16;
const UNIGRAM_LEVELS: usize = 256;

impl Codebook {
    fn uniform_default(n: usize) -> Codebook {
        let (lo, hi) = (MIN_LOGLOG, MAX_LOGLOG);
        let points = (0..n)
            .map(|i| lo + (hi - lo) * i as f64 / (n as f64 - 1.0))
            .collect();
        Codebook { points }
    }

    fn from(points: Vec<f64>) -> Codebook {
        Codebook { points }
    }

    fn build(log10probs: impl Iterator<Item = f64>, n: usize) -> Codebook {
        let mut loglogs: Vec<f64> = log10probs
            .map(to_loglog)
            .map(|l| l.clamp(MIN_LOGLOG, MAX_LOGLOG))
            .collect();
        if loglogs.is_empty() {
            return Codebook::uniform_default(n);
        }
        loglogs.sort_by(|a, b| a.total_cmp(b));
        loglogs.dedup();

        let min = loglogs[0];
        let max = loglogs[loglogs.len() - 1];

        let points = (0..n)
            .map(|i| min + (max - min) * i as f64 / (n as f64 - 1.0))
            .collect();
        Codebook { points }
    }

    fn quantize(&self, log10prob: f64) -> u8 {
        let x = to_loglog(log10prob);
        let last = self.points.len() - 1;
        if !x.is_finite() {
            return if x < 0.0 { 0 } else { last as u8 };
        }
        let idx = self.points.partition_point(|&p| p < x);
        match idx {
            0 => 0,
            i if i > last => last as u8,
            i => {
                let (a, b) = (i - 1, i);
                if (x - self.points[a]).abs() <= (self.points[b] - x).abs() {
                    a as u8
                } else {
                    b as u8
                }
            }
        }
    }

    fn unquantize(&self, q: u8) -> f64 {
        10.0_f64
            .powf(self.points[(q as usize).min(self.points.len() - 1)])
            .neg()
    }

    fn to_vec(&self) -> Vec<f64> {
        self.points.clone()
    }
}

fn to_loglog(log10prob: f64) -> f64 {
    log10prob.neg().log10()
}

impl_context_error!(pub StaticLmError);

#[cfg(test)]
mod test {
    use super::decode_varint;
    use crate::{
        dictionary::WordId,
        lm::{
            StaticLmCompiler,
            static_lm::{Codebook, LoadMode, StaticLm},
        },
    };

    #[test]
    fn simple_values() {
        assert_eq!(decode_varint(&[0x00], 0), (0, 1));
        assert_eq!(decode_varint(&[0x01], 0), (1, 1));
        assert_eq!(decode_varint(&[0x7F], 0), (127, 1));
    }

    #[test]
    fn multi_byte() {
        assert_eq!(decode_varint(&[0xAC, 0x02], 0), (300, 2));
        assert_eq!(decode_varint(&[0x80, 0x80, 0x01], 0), (16384, 3));
    }

    #[test]
    fn max_value() {
        // u32::MAX takes exactly 5 bytes, last byte = 0x0F
        assert_eq!(
            decode_varint(&[0xFF, 0xFF, 0xFF, 0xFF, 0x0F], 0),
            (u32::MAX, 5)
        );
    }

    #[test]
    fn respects_offset() {
        let data = [0xAA, 0xAC, 0x02];
        assert_eq!(decode_varint(&data, 1), (300, 2));
    }

    #[test]
    fn extra_bytes_ignored() {
        assert_eq!(decode_varint(&[0x2A, 0xFF, 0x01], 0), (42, 1));
    }

    #[test]
    #[should_panic(expected = "truncated")]
    fn truncated_input() {
        decode_varint(&[0x80], 0);
    }

    #[test]
    #[should_panic(expected = "truncated")]
    fn truncated_after_continuation() {
        decode_varint(&[0xFF, 0xFF], 0);
    }

    #[test]
    #[should_panic(expected = "truncated")]
    fn truncated_needing_fifth_byte() {
        decode_varint(&[0xFF; 4], 0);
    }

    #[test]
    #[should_panic(expected = "truncated")]
    fn offset_past_end() {
        decode_varint(&[0x01], 5);
    }

    #[test]
    #[should_panic(expected = "overflows")]
    fn overflow_fifth_byte() {
        decode_varint(&[0xFF, 0xFF, 0xFF, 0xFF, 0x10], 0);
    }

    #[test]
    #[should_panic(expected = "overflows")]
    fn overflow_fifth_byte_max() {
        decode_varint(&[0xFF, 0xFF, 0xFF, 0xFF, 0x7F], 0);
    }

    #[test]
    fn quantize_unquantize() {
        let e = 0.6;
        let cb = Codebook::uniform_default(256);
        assert!((0.0 - cb.unquantize(cb.quantize(0.0))).abs() < e);
        assert!((-1.0 - cb.unquantize(cb.quantize(-1.0))).abs() < e);
        assert!((-5.0 - cb.unquantize(cb.quantize(-5.0))).abs() < e);
        assert!((-10.0 - cb.unquantize(cb.quantize(-10.0))).abs() < e);
    }

    #[test]
    fn quantize_roundtrip_error() {
        let cb = Codebook::uniform_default(256);
        for i in 0..=255 {
            let q = cb.quantize(cb.unquantize(i as u8));
            assert_eq!(q, i as u8);
        }
    }

    /// Helper: compile, serialize, deserialize in the given mode, and return the LM.
    fn roundtrip(mode: LoadMode) -> StaticLm {
        let mut compiler = StaticLmCompiler::new();
        compiler.reserve_unigrams(1);
        compiler.insert_unigram(WordId(0), 0.01_f64.log10());
        compiler.insert_bigram(WordId(1), WordId(1), 0.02_f64.log10());
        compiler.insert_bigram(WordId(2), WordId(2), 0.03_f64.log10());
        compiler.insert_bigram(WordId(3), WordId(1), 0.04_f64.log10());
        compiler.insert_bigram(WordId(3), WordId(2), 0.05_f64.log10());

        let mut buf: Vec<u8> = vec![];
        compiler.to_writer(&mut buf).unwrap();

        StaticLm::from_reader(buf.as_slice(), mode).unwrap()
    }

    #[test]
    fn eager_mode_roundtrip() {
        let lm = roundtrip(LoadMode::Eager);

        let entries = [
            (1, 1, 0.02_f64.log10()),
            (2, 2, 0.03_f64.log10()),
            (3, 1, 0.04_f64.log10()),
            (3, 2, 0.05_f64.log10()),
        ];

        for &(row, col, expected_log10) in &entries {
            let got = lm
                .get(row, col)
                .expect(&format!("missing ({}, {})", row, col));
            let err = (got - expected_log10).abs();
            assert!(
                err < 0.1,
                "({},{}) expected ~{}, got {} (err={})",
                row,
                col,
                expected_log10,
                got,
                err
            );
        }

        assert_eq!(None, lm.get(2, 1));
        assert_eq!(None, lm.get(0, 3));
        assert_eq!(None, lm.get(5, 0));
    }

    #[test]
    fn lazy_mode_roundtrip() {
        let lm = roundtrip(LoadMode::Lazy);

        let entries = [
            (1, 1, 0.02_f64.log10()),
            (2, 2, 0.03_f64.log10()),
            (3, 1, 0.04_f64.log10()),
            (3, 2, 0.05_f64.log10()),
        ];

        for &(row, col, expected_log10) in &entries {
            let got = lm
                .get(row, col)
                .expect(&format!("missing ({}, {})", row, col));
            let err = (got - expected_log10).abs();
            assert!(
                err < 0.1,
                "({},{}) expected ~{}, got {} (err={})",
                row,
                col,
                expected_log10,
                got,
                err
            );
        }

        assert_eq!(None, lm.get(2, 1));
        assert_eq!(None, lm.get(0, 3));
        assert_eq!(None, lm.get(5, 0));
    }

    #[test]
    fn eager_and_lazy_agree() {
        // Both modes should return identical results for the same queries
        let eager = roundtrip(LoadMode::Eager);
        let lazy = roundtrip(LoadMode::Lazy);

        // Check all existing entries
        for row in 1..4 {
            for col in 1..4 {
                assert_eq!(
                    eager.get(row, col),
                    lazy.get(row, col),
                    "mismatch at ({}, {})",
                    row,
                    col
                );
            }
        }

        // Check some non-existing entries
        assert_eq!(eager.get(0, 1), lazy.get(0, 1));
        assert_eq!(eager.get(2, 0), lazy.get(2, 0));
        assert_eq!(eager.get(100, 0), lazy.get(100, 0));
    }

    #[test]
    fn delta_encoding_correctness() {
        let mut compiler = StaticLmCompiler::new();

        // Row 10: columns [100, 105, 200, 201, 5000]
        // Deltas:  [100,   5,  95,   1, 4799]
        for &col in &[100u32, 105, 200, 201, 5000] {
            compiler.insert_bigram(WordId(10), WordId(col), -2.0);
        }

        let mut buf: Vec<u8> = vec![];
        compiler.to_writer(&mut buf).unwrap();

        // Test both modes
        for mode in [LoadMode::Eager, LoadMode::Lazy] {
            let lm = StaticLm::from_reader(buf.as_slice(), mode).unwrap();

            for &col in &[100u32, 105, 200, 201, 5000] {
                assert!(
                    lm.get(10, col).is_some(),
                    "missing column {} in {:?} mode",
                    col,
                    mode
                );
            }

            assert!(lm.get(10, 99).is_none());
            assert!(lm.get(10, 101).is_none());
            assert!(lm.get(10, 5001).is_none());
        }
    }

    #[test]
    fn dcsr_compression_columns() {
        let mut compiler = StaticLmCompiler::new();

        // Row 0: 1000 unigram entries (columns 0..1000)
        compiler.reserve_unigrams(1000);
        for col in 0..1000u32 {
            compiler.insert_unigram(WordId(col), -3.0);
        }

        // Row 1: 500 bigram entries with clustered columns
        for col in (1000..2000u32).step_by(2) {
            compiler.insert_bigram(WordId(1), WordId(col), -4.0);
        }

        let mut buf: Vec<u8> = vec![];
        compiler.to_writer(&mut buf).unwrap();

        for mode in [LoadMode::Eager, LoadMode::Lazy] {
            let lm = StaticLm::from_reader(buf.as_slice(), mode).unwrap();

            assert!(lm.unigram(WordId(0)) > f64::NEG_INFINITY, "mode {:?}", mode);
            assert!(
                lm.unigram(WordId(999)) > f64::NEG_INFINITY,
                "mode {:?}",
                mode
            );
            assert!(lm.get(1, 1000).is_some(), "mode {:?}", mode);
            assert!(lm.get(1, 1998).is_some(), "mode {:?}", mode);
            assert!(lm.get(1, 1001).is_none(), "mode {:?}", mode);
        }
    }

    #[test]
    fn odd_entry_count_roundtrips_all_values() {
        let mut compiler = StaticLmCompiler::new();
        compiler.reserve_unigrams(1);
        for (i, p) in [0.02f64, 0.05, 0.1, 0.2, 0.4].into_iter().enumerate() {
            compiler.insert_bigram(WordId(1), WordId(i as u32), p.log10());
        }
        let mut buf = vec![];
        compiler.to_writer(&mut buf).unwrap();
        for mode in [LoadMode::Eager, LoadMode::Lazy] {
            let lm = StaticLm::from_reader(buf.as_slice(), mode).unwrap();
            for (i, p) in [0.02f64, 0.05, 0.1, 0.2, 0.4].iter().enumerate() {
                let got = lm.get(1, i as u32).expect("missing entry");
                assert!((got - p.log10()).abs() < 0.15, "entry {i}: {got}");
            }
        }
    }
}
