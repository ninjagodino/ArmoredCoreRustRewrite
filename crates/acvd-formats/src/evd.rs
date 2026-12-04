//! EVD mission-event script spike (`event/mission/chXXXX.evd`, inside the mission binder).
//!
//! The files start with `EVD\0`, a `0x00010000` version, and a fixed `0x68`-byte header made of
//! big-endian `u32` fields. Two layouts are proven from `ch0101.evd` (2472 B) and `common.evd`
//! (1004 B):
//!
//! * at `+0x10` the event-record count; records begin at `0x68`, `0x1C` bytes each
//!   (`tag, flags, id, param_count, offset, arg, next`);
//! * at `+0x20`/`+0x24` a label count/offset (records `0x10` bytes each);
//! * at `+0x40`/`+0x44` the trailing constant-table size/offset. `ch0101`'s table holds the
//!   mission entity ids `101001..101011` (`0x18a89..0x18a93`) plus floats and small ints;
//! * at `+0x4C` the total file size.
//!
//! The opcode stream itself is not decoded yet. `sheets/mission_steps.csv` is the declarative
//! fallback for `ch0101` (the plan explicitly allows it), while this reader preserves the raw
//! header, event records, constant table and strings as evidence.

use anyhow::{bail, ensure, Context, Result};

pub const MAGIC: &[u8; 4] = b"EVD\0";
pub const VERSION: u32 = 0x0100_0000;
/// Event records start after the fixed header.
pub const EVENT_TABLE_OFFSET: usize = 0x68;
/// `tag, flags, id, param_count, offset, arg, next`.
pub const EVENT_RECORD_SIZE: usize = 0x1C;

#[derive(Debug, Clone, PartialEq)]
pub struct EvdHeader {
    pub version: u32,
    /// All 24 header words after the magic, for fields whose meaning is not yet proven.
    pub words: [u32; 24],
}

impl EvdHeader {
    pub fn event_count(&self) -> u32 {
        self.words[2] // +0x10
    }

    pub fn label_count(&self) -> u32 {
        self.words[6] // +0x20
    }

    pub fn label_offset(&self) -> u32 {
        self.words[7] // +0x24
    }

    pub fn constant_size(&self) -> u32 {
        self.words[14] // +0x40
    }

    pub fn constant_offset(&self) -> u32 {
        self.words[15] // +0x44
    }

    pub fn trailing_count(&self) -> u32 {
        self.words[12] // +0x38
    }

    pub fn total_size(&self) -> u32 {
        self.words[17] // +0x4C
    }
}

/// One `0x1C` event record.
#[derive(Debug, Clone, PartialEq)]
pub struct EvdEvent {
    /// `+0x00`: record tag (5 for the first event of `ch0101`, 1 for plain events, 10/0 also seen).
    pub tag: u32,
    /// `+0x04`: always 0 in the samples.
    pub flags: u32,
    /// `+0x08`: script/event id (`0x0f`, `0x14`, `0x23`, ... `0x387` in `ch0101`).
    pub id: u32,
    /// `+0x0c`: operand count (`ch0101` values 1, 17, 4, 5, ...).
    pub param_count: u32,
    /// `+0x10`: operand/code offset.
    pub offset: u32,
    /// `+0x14`: extra argument (0 in the samples).
    pub arg: u32,
    /// `+0x18`: next record/link (`-1` for most).
    pub next: i32,
}

/// A `0x10` label record at `header.label_offset`.
#[derive(Debug, Clone, PartialEq)]
pub struct EvdLabel {
    pub kind: u32,
    pub offset: u32,
    pub pad: u32,
    pub flags: u32,
}

/// A raw operation word. Phase 0 does not decode the opcode encoding; this type keeps the words
/// (and their file offsets) so later phases can classify them without re-reading the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvdOp {
    pub offset: usize,
    pub word: u32,
}

/// A printable ASCII string and its byte offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvdString {
    pub offset: usize,
    pub value: String,
}

/// Raw EVD contents plus the decoded tables.
#[derive(Debug, Clone)]
pub struct EvdProgram {
    pub header: EvdHeader,
    pub events: Vec<EvdEvent>,
    pub labels: Vec<EvdLabel>,
    /// Big-endian words of the `+0x40`/`+0x44` constant table.
    pub constants: Vec<u32>,
    pub strings: Vec<EvdString>,
    pub data: Vec<u8>,
}

impl EvdProgram {
    /// Reads `event/mission/chXXXX.evd` from a disc.
    pub fn read_from_disc(disc: &crate::vfs::Disc, path: &str) -> Result<EvdProgram> {
        let bytes = disc
            .read(path)
            .with_context(|| format!("reading EVD `{path}`"))?;
        read(&bytes).with_context(|| format!("parsing `{path}`"))
    }

    /// The constant table as `u32`s (entity ids, floats and small ints).
    pub fn constants(&self) -> &[u32] {
        &self.constants
    }

    /// Entity ids in the constant table (`> 100_000`), in table order.
    pub fn entity_ids(&self) -> Vec<u32> {
        self.constants
            .iter()
            .copied()
            .filter(|v| *v > 100_000)
            .collect()
    }

    /// Reads `len` raw big-endian words starting at `offset` (for later opcode classification).
    pub fn raw_words(&self, offset: usize, len: usize) -> Result<Vec<EvdOp>> {
        ensure!(offset % 4 == 0, "EVD word offset {offset:#x} is not aligned");
        ensure!(
            offset + len * 4 <= self.data.len(),
            "EVD word range {offset:#x}+{len} is out of bounds"
        );
        (0..len)
            .map(|i| {
                let at = offset + i * 4;
                Ok(EvdOp {
                    offset: at,
                    word: u32_at(&self.data, at)?,
                })
            })
            .collect()
    }
}

/// Whether `data` starts with the EVD signature.
pub fn is_evd(data: &[u8]) -> bool {
    data.len() >= 4 && &data[..4] == MAGIC
}

fn u32_at(data: &[u8], at: usize) -> Result<u32> {
    let end = at.checked_add(4).context("EVD offset overflow")?;
    ensure!(end <= data.len(), "EVD reads past end at {at:#x}");
    Ok(u32::from_be_bytes(data[at..end].try_into().unwrap()))
}

/// Parses an EVD file.
pub fn read(data: &[u8]) -> Result<EvdProgram> {
    ensure!(is_evd(data), "not an EVD file");
    ensure!(data.len() >= 0x68, "EVD header truncated");

    let version = u32_at(data, 4)?;
    if version != VERSION {
        bail!("unsupported EVD version {version:#x}");
    }
    let mut words = [0u32; 24];
    for (i, word) in words.iter_mut().enumerate() {
        *word = u32_at(data, 8 + i * 4)?;
    }
    let header = EvdHeader { version, words };

    let total = header.total_size() as usize;
    ensure!(
        total == data.len(),
        "EVD header size {total} does not match file size {}",
        data.len()
    );

    let event_count = header.event_count() as usize;
    ensure!(
        EVENT_TABLE_OFFSET + event_count * EVENT_RECORD_SIZE <= data.len(),
        "EVD event table out of bounds"
    );
    let mut events = Vec::with_capacity(event_count);
    for i in 0..event_count {
        let at = EVENT_TABLE_OFFSET + i * EVENT_RECORD_SIZE;
        events.push(EvdEvent {
            tag: u32_at(data, at)?,
            flags: u32_at(data, at + 4)?,
            id: u32_at(data, at + 8)?,
            param_count: u32_at(data, at + 12)?,
            offset: u32_at(data, at + 16)?,
            arg: u32_at(data, at + 20)?,
            next: u32_at(data, at + 24)? as i32,
        });
    }

    let label_count = header.label_count() as usize;
    let label_offset = header.label_offset() as usize;
    ensure!(
        label_offset + label_count * 16 <= data.len(),
        "EVD label table out of bounds"
    );
    let mut labels = Vec::with_capacity(label_count);
    for i in 0..label_count {
        let at = label_offset + i * 16;
        labels.push(EvdLabel {
            kind: u32_at(data, at)?,
            offset: u32_at(data, at + 4)?,
            pad: u32_at(data, at + 8)?,
            flags: u32_at(data, at + 12)?,
        });
    }

    let constant_offset = header.constant_offset() as usize;
    let constant_size = header.constant_size() as usize;
    ensure!(
        constant_offset + constant_size <= data.len(),
        "EVD constant table out of bounds"
    );
    ensure!(
        constant_size % 4 == 0,
        "EVD constant table size {constant_size} is not a multiple of 4"
    );
    let mut constants = Vec::with_capacity(constant_size / 4);
    for at in (constant_offset..constant_offset + constant_size).step_by(4) {
        constants.push(u32_at(data, at)?);
    }

    Ok(EvdProgram {
        header,
        events,
        labels,
        constants,
        strings: strings(data),
        data: data.to_vec(),
    })
}

/// Printable ASCII runs of at least four bytes.
pub fn strings(data: &[u8]) -> Vec<EvdString> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i <= data.len() {
        let printable = i < data.len() && (0x20..=0x7e).contains(&data[i]);
        if printable {
            if i == start || start > i {
                start = i;
            }
        } else if i > start {
            if i - start >= 4 {
                out.push(EvdString {
                    offset: start,
                    value: String::from_utf8_lossy(&data[start..i]).into_owned(),
                });
            }
            start = i + 1;
        } else {
            start = i + 1;
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_evd_magic() {
        assert!(is_evd(b"EVD\0rest"));
        assert!(!is_evd(b"EVD"));
        assert!(!is_evd(b"MSB\0"));
    }

    #[test]
    fn strings_finds_ascii_runs() {
        let found = strings(b"\0\0event/mission/x.evd\0\0abcd\0");
        assert!(found.iter().any(|s| s.value == "event/mission/x.evd"));
        assert!(found.iter().any(|s| s.value == "abcd"));
    }

    #[test]
    fn vd_disc_reads_ch0101_evd() {
        let Some(disc) = crate::vfs::test_disc() else {
            return;
        };
        let evd = EvdProgram::read_from_disc(&disc, "event/mission/ch0101.evd").unwrap();
        assert_eq!(evd.header.version, VERSION);
        assert_eq!(evd.header.event_count(), 10);
        assert_eq!(evd.events.len(), 10);
        assert_eq!(evd.events[0].tag, 5);
        assert_eq!(evd.events[0].id, 0x0f);
        assert_eq!(evd.events[8].id, 0x387);
        assert_eq!(evd.header.label_count(), 8);
        assert_eq!(evd.header.constant_offset(), 0x834);
        assert_eq!(evd.header.constant_size(), 0x170);
        assert_eq!(evd.header.total_size() as usize, evd.data.len());
        let ids = evd.entity_ids();
        for id in 101001..=101011 {
            assert!(ids.contains(&id), "missing entity id {id}: {ids:?}");
        }
        let words = evd
            .raw_words(0x834, evd.header.constant_size() as usize / 4)
            .unwrap();
        assert_eq!(words[0].offset, 0x834);
        assert!(words.iter().any(|op| op.word == 101001));
    }

    #[test]
    fn vd_disc_reads_common_evd() {
        let Some(disc) = crate::vfs::test_disc() else {
            return;
        };
        let evd = EvdProgram::read_from_disc(&disc, "event/mission/common.evd").unwrap();
        assert_eq!(evd.header.event_count(), 3);
        assert_eq!(evd.events.len(), 3);
        assert_eq!(evd.header.total_size() as usize, evd.data.len());
    }
}
