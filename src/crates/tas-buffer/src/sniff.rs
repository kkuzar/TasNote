//! File kind detection from the first bytes.

/// Bytes that [`sniff`] reads.
pub const SNIFF_LEN: usize = 8192;

/// What a file looks like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Text the editor can show.
    Text {
        /// The encoding, from the byte order mark.
        encoding: Encoding,
        /// The line ending seen in the sniffed bytes.
        line_ending: LineEnding,
    },
    /// A NUL byte outside UTF-16: show a "binary file" state, not the text.
    Binary,
}

/// Text encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// UTF-8 without a byte order mark (also the guess for any other 8-bit text).
    Utf8,
    /// UTF-8 with the `EF BB BF` byte order mark.
    Utf8Bom,
    /// UTF-16 little endian (`FF FE` byte order mark).
    Utf16Le,
    /// UTF-16 big endian (`FE FF` byte order mark).
    Utf16Be,
}

/// Line ending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    /// `\n` only.
    Lf,
    /// `\r\n` only.
    Crlf,
    /// `\r` only (classic Mac OS).
    Cr,
    /// More than one kind.
    Mixed,
    /// No line break in the sniffed bytes.
    None,
}

/// Detects the kind of a file from its first [`SNIFF_LEN`] bytes (longer input is cut).
/// A byte order mark wins; otherwise a NUL byte means [`Kind::Binary`].
pub fn sniff(bytes: &[u8]) -> Kind {
    let head = &bytes[..bytes.len().min(SNIFF_LEN)];
    let (encoding, body) = if let Some(b) = head.strip_prefix(b"\xEF\xBB\xBF") {
        (Encoding::Utf8Bom, b)
    } else if let Some(b) = head.strip_prefix(b"\xFF\xFE") {
        (Encoding::Utf16Le, b)
    } else if let Some(b) = head.strip_prefix(b"\xFE\xFF") {
        (Encoding::Utf16Be, b)
    } else if head.contains(&0) {
        return Kind::Binary;
    } else {
        (Encoding::Utf8, head)
    };
    let units: Vec<u16> = match encoding {
        Encoding::Utf16Le => body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect(),
        Encoding::Utf16Be => body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect(),
        _ => body.iter().map(|&b| u16::from(b)).collect(),
    };
    let cut = bytes.len() > SNIFF_LEN;
    let (mut lf, mut crlf, mut cr) = (false, false, false);
    let mut i = 0;
    while i < units.len() {
        match (units[i], units.get(i + 1)) {
            (0x0A, _) => lf = true,
            (0x0D, Some(0x0A)) => {
                crlf = true;
                i += 1;
            }
            // A `\r` at the cut may be the first half of `\r\n`: ignore it.
            (0x0D, None) if cut => {}
            (0x0D, _) => cr = true,
            _ => {}
        }
        i += 1;
    }
    let line_ending = match (lf, crlf, cr) {
        (false, false, false) => LineEnding::None,
        (true, false, false) => LineEnding::Lf,
        (false, true, false) => LineEnding::Crlf,
        (false, false, true) => LineEnding::Cr,
        _ => LineEnding::Mixed,
    };
    Kind::Text {
        encoding,
        line_ending,
    }
}
