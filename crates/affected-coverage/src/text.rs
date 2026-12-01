//! Line and UTF-16 arithmetic over one source file.

/// No offset, line or slot.
pub(crate) const NONE: u32 = u32::MAX;

/// Offsets fit `u32`: sources larger than [`crate::MAX_SOURCE_BYTES`] are never read.
pub(crate) fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(NONE)
}

/// Byte offsets of line starts. Lines end at `\n`, as git and lcov count them.
#[derive(Debug)]
pub(crate) struct LineIndex {
    starts: Vec<u32>,
    len: u32,
}

impl LineIndex {
    pub(crate) fn new(source: &str) -> Self {
        let len = to_u32(source.len());
        let mut starts = vec![0];
        starts.extend(source.bytes().enumerate().filter(|(_, byte)| *byte == b'\n').map(|(at, _)| to_u32(at + 1)));
        // A trailing newline ends the last line; it does not start an empty one.
        if starts.len() > 1 && starts.last() == Some(&len) {
            starts.pop();
        }
        Self { starts, len }
    }

    pub(crate) fn count(&self) -> u32 {
        to_u32(self.starts.len())
    }

    /// The 1-based line holding byte `offset`.
    pub(crate) fn line_of(&self, offset: u32) -> u32 {
        to_u32(self.starts.partition_point(|start| *start <= offset)).max(1)
    }

    /// Byte offset where 1-based `line` starts.
    pub(crate) fn start(&self, line: u32) -> Option<u32> {
        self.starts.get(line.checked_sub(1)? as usize).copied()
    }

    /// Byte range of 1-based `line`, including its newline.
    pub(crate) fn range(&self, line: u32) -> Option<(u32, u32)> {
        let start = self.start(line)?;
        Some((start, self.starts.get(line as usize).copied().unwrap_or(self.len)))
    }
}

/// UTF-16 length of `text`, the unit V8 offsets and source-map columns count in.
pub(crate) fn utf16_len(text: &str) -> u32 {
    if text.is_ascii() { to_u32(text.len()) } else { to_u32(text.encode_utf16().count()) }
}

/// UTF-16 offsets of ascending byte `offsets` into `source`.
pub(crate) fn utf16_offsets(source: &str, offsets: impl Iterator<Item = u32>) -> Vec<u32> {
    if source.is_ascii() {
        return offsets.collect();
    }
    let mut chars = source.char_indices().peekable();
    let mut units = 0_u32;
    offsets
        .map(|offset| {
            while let Some((at, char)) = chars.peek().copied() {
                if to_u32(at) >= offset {
                    break;
                }
                units += to_u32(char.len_utf16());
                chars.next();
            }
            units
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{LineIndex, utf16_offsets};

    #[test]
    fn lines_end_at_newlines() {
        let index = LineIndex::new("a\nbc\n");
        assert_eq!(index.count(), 2);
        assert_eq!((index.line_of(0), index.line_of(1), index.line_of(2), index.line_of(4)), (1, 1, 2, 2));
        assert_eq!(index.range(2), Some((2, 5)));
        assert_eq!(LineIndex::new("").count(), 1);
        assert_eq!(LineIndex::new("a\nb").count(), 2);
    }

    #[test]
    fn utf16_counts_surrogate_pairs_twice() {
        let source = "é😀x";
        assert_eq!(utf16_offsets(source, [0, 2, 6, 7].into_iter()), [0, 1, 3, 4]);
    }
}
