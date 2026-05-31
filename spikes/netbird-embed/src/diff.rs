use std::io::Read;

/// Reads all bytes from a reader into a `Vec<u8>`.
pub fn read_all_bytes<R: Read>(mut reader: R) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf)?;
    Ok(buf)
}

/// Context window around a difference offset.
#[derive(Debug, PartialEq)]
pub struct DiffContext {
    /// Bytes 5 before .. 5 after the first differing offset.
    pub hex: String,
    /// Printable representation of the same window.
    pub printable: String,
}

/// Result of comparing expected vs actual byte slices.
#[derive(Debug, PartialEq)]
pub enum CompareResult {
    Equal,
    ContentDiff {
        offset: usize,
        expected_len: usize,
        actual_len: usize,
        context: DiffContext,
    },
    LengthMismatch {
        expected_len: usize,
        actual_len: usize,
    },
}

/// Compares `expected` against `actual` bytes.
///
/// Returns [`CompareResult::Equal`] when identical, [`CompareResult::LengthMismatch`]
/// when lengths differ, or [`CompareResult::ContentDiff`] with the first differing
/// offset and a short context window.
pub fn compare(expected: &[u8], actual: &[u8]) -> CompareResult {
    if expected == actual {
        return CompareResult::Equal;
    }

    if expected.len() != actual.len() {
        return CompareResult::LengthMismatch {
            expected_len: expected.len(),
            actual_len: actual.len(),
        };
    }

    let offset = expected
        .iter()
        .zip(actual.iter())
        .position(|(a, b)| a != b)
        .unwrap();

    let min_len = expected.len();
    let start = if offset >= 5 { offset - 5 } else { 0 };
    let end = std::cmp::min(offset + 5, min_len);

    let window = &expected[start..end];
    let hex = window
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<Vec<_>>()
        .join(" ");

    let printable = window
        .iter()
        .map(|b| if *b >= 0x20 && *b < 0x7f { *b as char } else { '.' })
        .collect();

    CompareResult::ContentDiff {
        offset,
        expected_len: expected.len(),
        actual_len: actual.len(),
        context: DiffContext { hex, printable },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compare_equal() {
        let data = b"hello world";
        assert_eq!(compare(data, data), CompareResult::Equal);
    }

    #[test]
    fn test_compare_equal_empty() {
        assert_eq!(compare(&[], &[]), CompareResult::Equal);
    }

    #[test]
    fn test_compare_single_byte_diff_at_42() {
        let mut expected = vec![0u8; 100];
        let mut actual = vec![0u8; 100];
        expected[42] = 0xaa;
        actual[42] = 0xbb;

        match compare(&expected, &actual) {
            CompareResult::ContentDiff {
                offset,
                expected_len,
                actual_len,
                ..
            } => {
                assert_eq!(offset, 42);
                assert_eq!(expected_len, 100);
                assert_eq!(actual_len, 100);
            }
            _ => panic!("expected ContentDiff"),
        }
    }

    #[test]
    fn test_compare_truncated() {
        let expected = b"hello world, this is a long string";
        let actual = &expected[..expected.len() - 10];

        match compare(expected, actual) {
            CompareResult::LengthMismatch {
                expected_len,
                actual_len,
            } => {
                assert_eq!(expected_len, expected.len());
                assert_eq!(actual_len, actual.len());
                assert_eq!(expected_len - actual_len, 10);
            }
            _ => panic!("expected LengthMismatch"),
        }
    }

    #[test]
    fn test_read_all_bytes() {
        let data = b"test data 1234";
        let result = read_all_bytes(&data[..]).unwrap();
        assert_eq!(result, data);
    }

    #[test]
    fn test_read_all_bytes_empty() {
        let result = read_all_bytes(&b""[..]).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn test_compare_fixture_equal() {
        let fixture = include_bytes!("../tests/fixtures/sse_expected.txt");
        assert_eq!(compare(fixture, fixture), CompareResult::Equal);
    }

    #[test]
    fn test_compare_fixture_flip_byte_42() {
        let fixture = include_bytes!("../tests/fixtures/sse_expected.txt");
        let mut actual = fixture.to_vec();
        actual[42] ^= 0xff;

        match compare(fixture, &actual) {
            CompareResult::ContentDiff { offset, .. } => {
                assert_eq!(offset, 42);
            }
            _ => panic!("expected ContentDiff"),
        }
    }

    #[test]
    fn test_compare_fixture_drop_last_10() {
        let fixture = include_bytes!("../tests/fixtures/sse_expected.txt");
        let actual = &fixture[..fixture.len() - 10];

        match compare(fixture, actual) {
            CompareResult::LengthMismatch {
                expected_len,
                actual_len,
            } => {
                assert_eq!(expected_len - actual_len, 10);
            }
            _ => panic!("expected LengthMismatch"),
        }
    }
}
