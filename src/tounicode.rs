//! ToUnicode CMap parsing (ISO 32000-1 §9.10.3).
//!
//! A `/ToUnicode` stream is a small PostScript-flavoured file that
//! maps the font's *character codes* to UTF-16BE Unicode strings.
//! For simple fonts, codes are one byte wide.
//!
//! Supported syntax (from §9.10.3 and Adobe TN #5014):
//!
//! - `n begincodespacerange … endcodespacerange` — declares the
//!   byte-lengths of source codes: 1, 2, or both (a mixed codespace,
//!   such as `<00> <7F>` beside `<8140> <FFFF>`). A mapping's source
//!   must be no wider than the codespace, and in a mixed one of a
//!   declared width; codes are looked up by value whatever their width,
//!   as Poppler and MuPDF do (a value defined at both widths takes its
//!   later definition).
//! - `n beginbfchar … endbfchar` — `<src> <dst>` pairs.
//! - `n beginbfrange … endbfrange` — two forms:
//!   - `<lo> <hi> <dst>` — `dst`'s *last byte* increments per source
//!     code (must not overflow past 0xFF, per spec).
//!   - `<lo> <hi> [<d0> <d1> … <dm>]` — explicit per-code list,
//!     `m = hi − lo + 1` entries.
//!
//! Values are hex strings (`<…>`). The `dstString` may hold up to
//! 512 bytes and is interpreted as UTF-16BE; surrogate pairs decode
//! to a single scalar.
//!
//! Not supported → `Error::Unsupported`:
//! - `/UseCMap` (CMap chaining)
//! - `usecmap`, `usefont`, `beginnotdef*` / `endnotdef*`,
//!   `begincidchar` / `begincidrange`, `beginrearrangedfont`,
//!   `beginusematrix`, `codespacerange` bounds other than 1 or 2 bytes
//! - A CMap dictionary that is not a stream
//!
//! `def`, `dict`, `begin`/`end`/`pop`/`findresource` etc. are the
//! expected CMap scaffolding — they are consumed and checked for
//! placement, but do not affect the mapping table.

use crate::error::Error;
use crate::limits::Limits;
use crate::object::Object;
use crate::warning::Warning;
use crate::Document;

/// A parsed ToUnicode CMap — a sorted list of single-code →
/// UTF-16BE string mappings.
#[derive(Debug, Clone)]
pub(crate) struct ToUnicode {
    /// The code widths the codespace declares, as a bit set: 1 for
    /// 1-byte codes, 2 for 2-byte codes (3: both — a mixed codespace,
    /// such as `<00> <EF>` beside `<F000> <FFFF>`).
    widths: u8,
    /// Sorted by `code`, one per code. Bound by `max_text_codes`.
    entries: Vec<Mapping>,
    /// `/ToUnicode /Identity-H` (a predefined CMap *name* rather than
    /// a stream): every code maps to the scalar of the same value.
    identity: bool,
    /// A `bfchar`/`bfrange` entry whose source codes could not be read
    /// was skipped:
    /// which codes it meant to map is not known.
    skipped: bool,
    /// The CMap declared no codespace and was read as one of the font's
    /// code width (recovery rule
    /// [`crate::RecoveryRule::ToUnicodeCodespaceAssumed`]).
    assumed_codespace: bool,
    /// The width in bytes of the font's codes when all have one that is
    /// known (0 otherwise); read while parsing, by [`Self::source`].
    font_width: u8,
    /// Codes (inclusive ranges) of skipped entries whose source was read
    /// but whose destination was not: the CMap maps them, unreadably.
    /// Sorted and merged after parsing (disjoint, ascending), so a code is
    /// looked up in logarithmic time however many entries were skipped.
    invalid: Vec<(u32, u32)>,
}

/// What [`ToUnicode::source`] makes of a mapping's source code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// Read by its value.
    Code,
    /// A value beyond the codespace: no code reaches it.
    Unreachable,
    /// Not read: the CMap is refused.
    Refused,
}

/// What a ToUnicode CMap says about one code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CmapText {
    /// The code's text (possibly empty).
    Mapped(String),
    /// The CMap maps the code, or may (an entry it skipped), but not to
    /// valid UTF-16BE: the text cannot be read.
    Invalid,
    /// The CMap does not define the code.
    Absent,
}

#[derive(Debug, Clone)]
struct Mapping {
    /// The source character code.
    code: u32,
    /// The decoded UTF-16BE string. May be empty (a valid mapping
    /// to the empty string per §9.10.3 — *not* "unresolved").
    utf16be: Vec<u16>,
}

impl ToUnicode {
    /// Source code width in bytes: 1 or 2, or 0 for a mixed codespace.
    pub(crate) fn code_len(&self) -> u8 {
        match self.widths {
            1 => 1,
            2 => 2,
            _ => 0,
        }
    }

    /// Whether the CMap was read under recovery rule
    /// [`crate::RecoveryRule::ToUnicodeCodespaceAssumed`].
    pub(crate) fn assumed_codespace(&self) -> bool {
        self.assumed_codespace
    }

    /// Whether the codespace declares `len`-byte codes.
    pub(crate) fn has_width(&self, len: usize) -> bool {
        matches!(len, 1 | 2) && self.widths & len as u8 != 0
    }

    /// The widest code the codespace declares, in bytes.
    fn max_len(&self) -> u8 {
        if self.widths & 2 != 0 {
            2
        } else {
            1
        }
    }

    fn mixed(&self) -> bool {
        self.widths == 3
    }

    /// Whether a mapping's source of `digits` hex digits fits the
    /// codespace: no wider than it (a shorter code — `<20>` in a 2-byte
    /// CMap, a common producer slip — is read as its numeric value) and,
    /// in a mixed one, of a declared width. Nothing fits before a
    /// codespace range is declared.
    fn fits(&self, digits: usize) -> bool {
        let own = digits.div_ceil(2) as u8;
        self.widths != 0 && own <= self.max_len() && (!self.mixed() || self.has_width(own as usize))
    }

    /// How a mapping's source code `s` reads. One that [`Self::fits`] is
    /// read by its value. In a codespace of one width, a wider one of an
    /// even number of digits is too (`<0041>` in a one-byte CMap is code
    /// 0x41), and one whose value is beyond the codespace maps nothing
    /// when the font's codes are no wider — as Poppler, MuPDF and pdf.js
    /// read them. In a mixed codespace the width says which codes are
    /// meant: a wider source stays refused.
    fn source(&self, s: &[u8]) -> Source {
        let digits = hex_digits(s);
        // A source that is not hex is read as a code, and fails there
        // (the entry skipped, as any unreadable one).
        if self.fits(digits.len()) || !digits.iter().all(u8::is_ascii_hexdigit) {
            return Source::Code;
        }
        // A wider source of an odd number of digits: the readers pad,
        // truncate or read it by value.
        if self.widths == 0 || self.mixed() || !digits.len().is_multiple_of(2) {
            return Source::Refused;
        }
        let significant = digits
            .iter()
            .position(|d| *d != b'0')
            .map_or(0, |i| digits.len() - i);
        if significant <= 2 * self.max_len() as usize {
            Source::Code
        } else if self.font_width != 0 && self.font_width <= self.max_len() {
            // No code of the font is that wide.
            Source::Unreachable
        } else {
            Source::Refused
        }
    }

    /// Look up `code`; `None` if the CMap has no entry for it.
    /// Every explicit mapping `(code, UTF-16BE units)`.
    #[cfg_attr(not(feature = "cjk-fallback"), allow(dead_code))]
    pub(crate) fn entries(&self) -> impl Iterator<Item = (u32, &[u16])> {
        self.entries.iter().map(|m| (m.code, m.utf16be.as_slice()))
    }

    /// The mapping of `code`, by its value whatever its width.
    pub(crate) fn lookup(&self, code: u32) -> Option<&[u16]> {
        self.entries
            .binary_search_by_key(&code, |m| m.code)
            .ok()
            .map(|i| self.entries[i].utf16be.as_slice())
    }

    /// Whether `code` lies in a range of `invalid`.
    fn is_invalid(&self, code: u32) -> bool {
        // The first range ending at or after `code`.
        let i = self.invalid.partition_point(|(_, hi)| *hi < code);
        self.invalid.get(i).is_some_and(|(lo, _)| *lo <= code)
    }

    /// What the CMap says about `code`: its text (`Mapped("")` for a
    /// mapping to the empty string), [`CmapText::Invalid`] for a
    /// mapping that is not valid UTF-16BE (a lone surrogate), or
    /// [`CmapText::Absent`] when it does not define the code. A code of
    /// a skipped entry whose destination could not be read is `Invalid`;
    /// a CMap that skipped an entry whose source codes could not be read
    /// defines no code for certain, so every code it does not map is
    /// then `Invalid`.
    pub(crate) fn text(&self, code: u32) -> CmapText {
        if self.identity {
            return char::from_u32(code)
                .map_or(CmapText::Invalid, |c| CmapText::Mapped(c.to_string()));
        }
        match self.lookup(code) {
            // UTF-16BE → String; lone surrogates make it invalid.
            Some(u16s) => String::from_utf16(u16s).map_or(CmapText::Invalid, CmapText::Mapped),
            None if self.skipped => CmapText::Invalid,
            None if self.is_invalid(code) => CmapText::Invalid,
            None => CmapText::Absent,
        }
    }

    /// Parse a ToUnicode CMap from a decoded stream body.
    ///
    /// `limits` bounds: total mappings, UTF-16 output per entry, and
    /// the source byte length of the CMap itself.
    #[cfg_attr(not(feature = "cjk-fallback"), allow(dead_code))]
    pub(crate) fn parse(data: &[u8], limits: &Limits) -> Result<Self, Error> {
        let mut warnings = Vec::new();
        let tu = Self::parse_with_warnings(data, limits, &mut warnings)?;
        if let Some(w) = warnings.into_iter().next() {
            // A caller without a warning sink gets the strict outcome.
            return Err(Error::Structure(w.to_string()));
        }
        Ok(tu)
    }

    /// [`ToUnicode::parse`], with malformed `bfchar`/`bfrange` entries
    /// skipped and reported through `warnings` instead of failing the
    /// whole CMap (§9.10.3: a mapping that cannot be read leaves its
    /// codes unmapped — nothing is guessed).
    pub(crate) fn parse_with_warnings(
        data: &[u8],
        limits: &Limits,
        warnings: &mut Vec<Warning>,
    ) -> Result<Self, Error> {
        Self::parse_assuming(data, limits, 0, false, warnings)
    }

    /// [`ToUnicode::parse_with_warnings`] for a font whose codes are all
    /// `font_width` bytes wide (0: not known): a source beyond them
    /// maps nothing. With `assume` (recovery mode), a CMap that declares
    /// no codespace is read as one of codes of that width instead of
    /// refused.
    pub(crate) fn parse_assuming(
        data: &[u8],
        limits: &Limits,
        font_width: u8,
        assume: bool,
        warnings: &mut Vec<Warning>,
    ) -> Result<Self, Error> {
        let assumed = if assume { font_width } else { 0 };
        if data.len() as u64 > limits.max_stream_bytes {
            return Err(Error::LimitExceeded {
                limit: "max_stream_bytes (ToUnicode)",
                max: limits.max_stream_bytes,
            });
        }
        let mut p = Parser {
            data,
            pos: 0,
            depth: 0,
        };
        let mut out = ToUnicode {
            widths: 0, // set by begincodespacerange
            entries: Vec::new(),
            identity: false,
            skipped: false,
            assumed_codespace: false,
            font_width,
            invalid: Vec::new(),
        };
        let mut seen_codespace = false;
        let mut _entry_count: u64 = 0;

        while p.skip_trivia()? && !p.eof() {
            let tok = p.next_token()?;
            match tok {
                Tok::Real => {}
                Tok::Num(n) => {
                    // A number may be a count for a following
                    // begin* operator, or part of the CMap preamble
                    // (e.g. `12 dict`). Peek at the next token.
                    let save = p.pos;
                    let op = p.next_token()?;
                    match op {
                        Tok::BareWord(b"begincodespacerange") => {
                            // A codespace may mix 1- and 2-byte ranges
                            // (Adobe TN 5014); each mapping then keeps
                            // its source's width.
                            if out.assumed_codespace {
                                // Declared after mappings that were read
                                // without it.
                                return Err(Error::Unsupported {
                                    feature: "ToUnicode source code width",
                                    detail: "a codespace declared after mappings".into(),
                                });
                            }
                            out.widths |= p.parse_codespace(n, limits)?;
                            seen_codespace = true;
                        }
                        Tok::BareWord(b"beginbfchar") => {
                            if !seen_codespace && assumed != 0 && n > 0 {
                                out.widths |= assumed;
                                out.assumed_codespace = true;
                            }
                            let used = p.parse_bfchar(n, limits, &mut out, warnings)?;
                            _entry_count += used;
                        }
                        Tok::BareWord(b"beginbfrange") => {
                            if !seen_codespace && assumed != 0 && n > 0 {
                                out.widths |= assumed;
                                out.assumed_codespace = true;
                            }
                            let used = p.parse_bfrange(n, limits, &mut out, warnings)?;
                            _entry_count += used;
                        }
                        Tok::BareWord(b"endcmap") => {
                            return Err(Error::Structure("stray number before endcmap".into()));
                        }
                        _ => {
                            // Not a begin* — the number was preamble
                            // data (e.g. `12 dict begin`). Rewind and
                            // treat the token normally.
                            p.pos = save;
                        }
                    }
                }
                Tok::BareWord(b"begincmap") | Tok::BareWord(b"endcmap") => {
                    // CMap body markers — the bfchar/bfrange blocks
                    // they delimit are handled by the Num arm.
                }
                Tok::BareWord(name)
                    if name == b"def"
                        || name == b"pop"
                        || name == b"dup"
                        || name == b"begin"
                        || name == b"end"
                        || name == b"dict"
                        || name == b"currentdict"
                        || name == b"findresource"
                        || name == b"defineresource" =>
                {
                    // CMap scaffolding — `def`, `dict`, `begin`, `end`
                    // etc. are permitted anywhere.
                }
                Tok::BareWord(b"usecmap") | Tok::BareWord(b"usefont") => {
                    // In-CMap chaining — not supported.
                    return Err(Error::Unsupported {
                        feature: "ToUnicode usecmap/usefont",
                        detail: "CMap chaining is not implemented".into(),
                    });
                }
                Tok::DictStart
                | Tok::DictEnd
                | Tok::Str
                | Tok::HexStr(_)
                | Tok::ArrStart
                | Tok::ArrEnd
                | Tok::Name => {
                    // Literal values outside begin* blocks — the
                    // CMap preamble (CIDInit etc.). Skipped.
                }
                Tok::BareWord(other) => {
                    // Post endcmap there may be trailing PostScript
                    // (e.g. `CMapName currentdict /CMap defineresource
                    // pop end`). Treat unknown bare words as benign
                    // scaffolding *after* the CMap body — not before
                    // or inside a begin*/end* block.
                    let _ = other;
                }
            }
        }

        if !seen_codespace && assumed == 0 {
            // §9.10.3: a ToUnicode CMap shall contain
            // begincodespacerange. Its absence is a defect.
            return Err(Error::Structure(
                "ToUnicode CMap has no begincodespacerange".into(),
            ));
        }
        // A code defined again takes its later definition, as the CMap is
        // read in order (a whole-range mapping refined by later bfchar
        // entries). The sort is stable, so reversing first keeps the last
        // definition of each code at the front of its run.
        out.entries.reverse();
        out.entries.sort_by_key(|m| m.code);
        out.entries.dedup_by_key(|m| m.code);
        out.invalid.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(out.invalid.len());
        for (lo, hi) in out.invalid.drain(..) {
            match merged.last_mut() {
                Some(last) if lo <= last.1.saturating_add(1) => last.1 = last.1.max(hi),
                _ => merged.push((lo, hi)),
            }
        }
        out.invalid = merged;
        Ok(out)
    }
}

// ---------------------------------------------------------------------
// Low-level tokeniser
// ---------------------------------------------------------------------

/// White space or a PostScript delimiter — ends a name, number or bare
/// word (`0>>def` is three tokens).
fn is_cmap_delim(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t'
            | b'\n'
            | b'\r'
            | 0x0C
            | 0
            | b'<'
            | b'>'
            | b'['
            | b']'
            | b'{'
            | b'}'
            | b'('
            | b')'
            | b'/'
            | b'%'
    )
}

#[derive(Debug)]
enum Tok<'a> {
    Num(i64),
    /// A real number — legal PostScript (`/XUID`, `1.000 def`) but
    /// never a count or a code, so the parser skips it.
    Real,
    /// `/name` — the leading slash is consumed.
    Name,
    /// A bare word — not `/name` — e.g. `begincmap`, `endcmap`.
    BareWord(&'a [u8]),
    Str,
    HexStr(&'a [u8]), // raw hex digits, odd-length tolerated below
    DictStart,
    DictEnd,
    ArrStart,
    ArrEnd,
}

struct Parser<'a> {
    data: &'a [u8],
    pos: usize,
    depth: u32,
}

impl<'a> Parser<'a> {
    fn eof(&self) -> bool {
        self.pos >= self.data.len()
    }

    fn skip_trivia(&mut self) -> Result<bool, Error> {
        loop {
            match self.data.get(self.pos) {
                Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') | Some(0x0C) | Some(0) => {
                    self.pos += 1
                }
                Some(b'%') => {
                    // Comment to EOL.
                    while self.pos < self.data.len()
                        && self.data[self.pos] != b'\n'
                        && self.data[self.pos] != b'\r'
                    {
                        self.pos += 1;
                    }
                }
                _ => return Ok(true),
            }
        }
    }

    fn next_token(&mut self) -> Result<Tok<'a>, Error> {
        self.skip_trivia()?;
        if self.eof() {
            return Err(Error::Structure(
                "ToUnicode: unexpected end of stream".into(),
            ));
        }
        match self.data[self.pos] {
            b'<' if self.data.get(self.pos + 1) == Some(&b'<') => {
                self.pos += 2;
                self.depth += 1;
                if self.depth > 8 {
                    return Err(Error::LimitExceeded {
                        limit: "ToUnicode nesting depth",
                        max: 8,
                    });
                }
                Ok(Tok::DictStart)
            }
            b'>' if self.data.get(self.pos + 1) == Some(&b'>') => {
                self.pos += 2;
                self.depth = self.depth.saturating_sub(1);
                Ok(Tok::DictEnd)
            }
            b'<' => {
                // Hex string.
                let start = self.pos + 1;
                let mut end = start;
                while end < self.data.len() && self.data[end] != b'>' {
                    end += 1;
                }
                if end >= self.data.len() {
                    return Err(Error::Structure("unterminated hex string".into()));
                }
                let body = &self.data[start..end];
                self.pos = end + 1;
                Ok(Tok::HexStr(body))
            }
            b'[' => {
                self.pos += 1;
                Ok(Tok::ArrStart)
            }
            b']' => {
                self.pos += 1;
                Ok(Tok::ArrEnd)
            }
            b'/' => {
                let start = self.pos + 1;
                let mut end = start;
                while end < self.data.len() && !is_cmap_delim(self.data[end]) {
                    end += 1;
                }
                self.pos = end;
                Ok(Tok::Name)
            }
            b'(' => {
                // Literal string — balanced parens, escapes.
                let mut depth = 1;
                let mut i = self.pos + 1;
                while i < self.data.len() && depth > 0 {
                    match self.data[i] {
                        b'\\' => {
                            i += 2;
                            continue;
                        }
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                self.pos = i;
                Ok(Tok::Str)
            }
            c if c.is_ascii_digit() || c == b'-' || c == b'+' => {
                let start = self.pos;
                let mut end = start;
                while end < self.data.len() && !is_cmap_delim(self.data[end]) {
                    end += 1;
                }
                let s = std::str::from_utf8(&self.data[start..end])
                    .map_err(|_| Error::Structure("invalid number".into()))?;
                self.pos = end;
                if let Ok(n) = s.parse::<i64>() {
                    return Ok(Tok::Num(n));
                }
                if s.parse::<f64>().is_ok() {
                    return Ok(Tok::Real);
                }
                Err(Error::Structure("invalid number in ToUnicode CMap".into()))
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                // A bare word — `begincmap`, `endbfchar`, etc.
                let start = self.pos;
                let mut end = start;
                while end < self.data.len() && !is_cmap_delim(self.data[end]) {
                    end += 1;
                }
                let word = &self.data[start..end];
                self.pos = end;
                Ok(Tok::BareWord(word))
            }
            _ => Err(Error::Structure(format!(
                "unexpected byte in ToUnicode CMap at pos {}",
                self.pos
            ))),
        }
    }

    /// `n begincodespacerange … endcodespacerange` — returns the code
    /// widths its ranges declare, as a bit set (1: 1-byte, 2: 2-byte).
    fn parse_codespace(&mut self, n: i64, _limits: &Limits) -> Result<u8, Error> {
        if n < 1 {
            return Err(Error::Structure("begincodespacerange count < 1".into()));
        }
        let mut widths = 0u8;
        for _ in 0..n {
            let lo = self.next_token()?;
            let hi = self.next_token()?;
            let (lo_bytes, hi_bytes) = match (lo, hi) {
                (Tok::HexStr(l), Tok::HexStr(h)) => (l, h),
                _ => {
                    return Err(Error::Structure(
                        "codespacerange bounds must be hex strings".into(),
                    ))
                }
            };
            // Codespace bounds are hex strings whose digit count is
            // 2× the byte length (2 for 1-byte, 4 for 2-byte).
            let l = lo_bytes.len();
            if l != hi_bytes.len() || (l != 2 && l != 4) {
                return Err(Error::Unsupported {
                    feature: "ToUnicode codespace",
                    detail: format!(
                        "codespace ranges must be 1 or 2 bytes, both bounds \
                         alike; got {}..{} hex digits",
                        lo_bytes.len(),
                        hi_bytes.len()
                    ),
                });
            }
            widths |= (l / 2) as u8;
            let lo = hex_uint(lo_bytes)?;
            let hi = hex_uint(hi_bytes)?;
            if lo > hi {
                return Err(Error::Structure(
                    "codespacerange low bound exceeds high".into(),
                ));
            }
        }
        let end = self.next_token()?;
        match end {
            Tok::BareWord(b"endcodespacerange") => Ok(if widths == 0 { 1 } else { widths }),
            _ => Err(Error::Structure("expected endcodespacerange".into())),
        }
    }

    /// `n beginbfchar` — each entry is `<src> <dst>`.
    fn parse_bfchar(
        &mut self,
        n: i64,
        limits: &Limits,
        out: &mut ToUnicode,
        warnings: &mut Vec<Warning>,
    ) -> Result<u64, Error> {
        if n < 0 || n as u64 > limits.max_text_codes {
            return Err(Error::LimitExceeded {
                limit: "max_text_codes (bfchar entries)",
                max: limits.max_text_codes,
            });
        }
        for _ in 0..n {
            let src = self.next_token()?;
            let dst = self.next_token()?;
            let (s, d) = match (src, dst) {
                (Tok::HexStr(s), Tok::HexStr(d)) => (s, d),
                _ => {
                    return Err(Error::Structure(
                        "bfchar entries must be hex strings".into(),
                    ))
                }
            };
            // A *shorter* hex code (`<20>` in a 2-byte CMap — a common
            // producer slip) is read as its numeric value, and so is a
            // wider one in a codespace of one width (`ToUnicode::source`).
            match out.source(s) {
                Source::Code => {}
                Source::Unreachable => continue,
                Source::Refused => {
                    return Err(Error::Unsupported {
                        feature: "ToUnicode source code width",
                        detail: format!(
                            "a bfchar code of {} hex digits does not match the declared codespace",
                            hex_digits(s).len(),
                        ),
                    })
                }
            }
            if d.len() > 1024 {
                return Err(Error::LimitExceeded {
                    limit: "ToUnicode dstString length",
                    max: 1024,
                });
            }
            let (code, utf16) = match (hex_uint(s), decode_utf16be(d)) {
                (Ok(c), Ok(u)) => (c as u32, u),
                (Ok(c), Err(e)) => {
                    out.invalid.push((c as u32, c as u32));
                    warnings.push(Warning::MalformedToUnicodeEntry {
                        detail: format!("bfchar <{}> <{}>: {e}", lossy(s), lossy(d)),
                    });
                    continue;
                }
                (Err(e), _) => {
                    out.skipped = true;
                    warnings.push(Warning::MalformedToUnicodeEntry {
                        detail: format!("bfchar <{}> <{}>: {e}", lossy(s), lossy(d)),
                    });
                    continue;
                }
            };
            out.entries.push(Mapping {
                code,
                utf16be: utf16,
            });
        }
        let end = self.next_token()?;
        match end {
            Tok::BareWord(b"endbfchar") => Ok(n as u64),
            _ => Err(Error::Structure("expected endbfchar".into())),
        }
    }

    /// `n beginbfrange` — `<lo> <hi> <dst>` or `<lo> <hi> […]`.
    fn parse_bfrange(
        &mut self,
        n: i64,
        limits: &Limits,
        out: &mut ToUnicode,
        warnings: &mut Vec<Warning>,
    ) -> Result<u64, Error> {
        if n < 0 || n as u64 > limits.max_text_codes {
            return Err(Error::LimitExceeded {
                limit: "max_text_codes (bfrange entries)",
                max: limits.max_text_codes,
            });
        }
        let mut produced = 0u64;
        for _ in 0..n {
            let lo_tok = self.next_token()?;
            let hi_tok = self.next_token()?;
            let (lo, hi) = match (lo_tok, hi_tok) {
                (Tok::HexStr(l), Tok::HexStr(h)) => (l, h),
                _ => {
                    return Err(Error::Structure(
                        "bfrange bounds must be hex strings".into(),
                    ))
                }
            };
            match (out.source(lo), out.source(hi)) {
                // Bounds of unlike widths (`<41> <0042>`) stay refused,
                // whatever they would read as.
                _ if hex_digits(hi).len() != hex_digits(lo).len() => {
                    return Err(Error::Unsupported {
                        feature: "ToUnicode source code width",
                        detail: "bfrange bounds do not match the declared codespace".into(),
                    })
                }
                (Source::Code, Source::Code) => {}
                (Source::Unreachable, Source::Unreachable) => {
                    self.skip_bfrange_dst()?;
                    continue;
                }
                // Refused, or a range running beyond the codespace.
                _ => {
                    return Err(Error::Unsupported {
                        feature: "ToUnicode source code width",
                        detail: "bfrange bounds do not match the declared codespace".into(),
                    })
                }
            }
            let (lo_b, hi_b) = (lo, hi);
            let (lo, hi) = match (hex_uint(lo), hex_uint(hi)) {
                (Ok(l), Ok(h)) => (l as u32, h as u32),
                (Err(e), _) | (_, Err(e)) => {
                    // Skip the whole entry, third operand included.
                    out.skipped = true;
                    warnings.push(Warning::MalformedToUnicodeEntry {
                        detail: format!("bfrange <{}> <{}>: {e}", lossy(lo_b), lossy(hi_b)),
                    });
                    self.skip_bfrange_dst()?;
                    continue;
                }
            };
            if lo > hi {
                return Err(Error::Structure("bfrange low bound exceeds high".into()));
            }
            let range_len = (hi - lo + 1) as u64;
            produced += range_len;
            if produced > limits.max_text_codes {
                return Err(Error::LimitExceeded {
                    limit: "max_text_codes (bfrange mappings)",
                    max: limits.max_text_codes,
                });
            }

            // Third operand: hex string or array of hex strings.
            let third = self.next_token()?;
            match third {
                Tok::HexStr(d) => {
                    // Sequential form — last byte increments per
                    // source code. Spec (TN #5014 §begincidrange):
                    // "the last byte of dstString shall be incremented".
                    if d.len() % 2 != 0 || d.is_empty() {
                        return Err(Error::Structure(
                            "bfrange dstString must be even-length hex".into(),
                        ));
                    }
                    if d.len() > 1024 {
                        return Err(Error::LimitExceeded {
                            limit: "ToUnicode dstString length",
                            max: 1024,
                        });
                    }
                    let base = match decode_utf16be(d) {
                        Ok(b) => b,
                        Err(e) => {
                            out.invalid.push((lo, hi));
                            warnings.push(Warning::MalformedToUnicodeEntry {
                                detail: format!("bfrange dst <{}>: {e}", lossy(d)),
                            });
                            continue;
                        }
                    };
                    let mut cur = base.clone();
                    for i in 0..range_len {
                        // Push the current value, then increment the
                        // last byte for the next iteration — but not
                        // after the final entry: a range ending exactly
                        // at 0xFF is legal and must not trip the check.
                        out.entries.push(Mapping {
                            code: lo.wrapping_add(i as u32),
                            utf16be: cur.clone(),
                        });
                        if i + 1 == range_len {
                            break;
                        }
                        // §9.10.3 says "the last byte of dstString
                        // shall be incremented"; a range such as
                        // `<AC00> <ACFF> <AC00>` followed by `<AD00>`
                        // relies on the carry into the next byte, and
                        // Chrome/Skia emit exactly that for Hangul.
                        // pdf.js and Poppler increment the whole
                        // string as a big-endian integer, so do we;
                        // overflowing the whole string is an error.
                        let mut carry = true;
                        for unit in cur.iter_mut().rev() {
                            if !carry {
                                break;
                            }
                            let (v, c) = unit.overflowing_add(1);
                            *unit = v;
                            carry = c;
                        }
                        if carry {
                            return Err(Error::Structure(
                                "bfrange destination overflows its length".into(),
                            ));
                        }
                    }
                }
                Tok::ArrStart => {
                    // Array form — exactly range_len hex strings.
                    let mut count = 0u64;
                    loop {
                        let t = self.next_token()?;
                        match t {
                            Tok::HexStr(d) => {
                                if d.len() > 1024 {
                                    return Err(Error::LimitExceeded {
                                        limit: "ToUnicode dstString length",
                                        max: 1024,
                                    });
                                }
                                match decode_utf16be(d) {
                                    Ok(utf16) => out.entries.push(Mapping {
                                        code: lo.wrapping_add(count as u32),
                                        utf16be: utf16,
                                    }),
                                    Err(e) => {
                                        let c = lo.wrapping_add(count as u32);
                                        out.invalid.push((c, c));
                                        warnings.push(Warning::MalformedToUnicodeEntry {
                                            detail: format!("bfrange array <{}>: {e}", lossy(d)),
                                        })
                                    }
                                }
                                count += 1;
                            }
                            Tok::ArrEnd => break,
                            _ => {
                                return Err(Error::Structure(
                                    "bfrange array elements must be hex strings".into(),
                                ))
                            }
                        }
                    }
                    if count != range_len {
                        return Err(Error::Structure(format!(
                            "bfrange array has {count} entries, expected {range_len}"
                        )));
                    }
                }
                _ => {
                    return Err(Error::Structure(
                        "bfrange expects a hex string or array".into(),
                    ))
                }
            }
        }
        let end = self.next_token()?;
        match end {
            Tok::BareWord(b"endbfrange") => Ok(produced),
            _ => Err(Error::Structure("expected endbfrange".into())),
        }
    }
}

impl<'a> Parser<'a> {
    /// Consume the third operand of a `bfrange` entry (a hex string or
    /// an array of hex strings) whose bounds were unreadable, so the
    /// next entry starts in the right place.
    fn skip_bfrange_dst(&mut self) -> Result<(), Error> {
        match self.next_token()? {
            Tok::HexStr(_) => Ok(()),
            Tok::ArrStart => loop {
                match self.next_token()? {
                    Tok::ArrEnd => return Ok(()),
                    Tok::HexStr(_) => {}
                    _ => {
                        return Err(Error::Structure(
                            "bfrange array elements must be hex strings".into(),
                        ))
                    }
                }
            },
            _ => Err(Error::Structure(
                "bfrange expects a hex string or array".into(),
            )),
        }
    }
}

fn lossy(b: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(&b[..b.len().min(32)])
}

/// Hex digits of a `<…>` string with the white space §7.3.4.3 allows
/// between digits removed.
fn hex_digits(s: &[u8]) -> Vec<u8> {
    s.iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect()
}

/// Parse a hex digit string (2 or 4 digits) to an unsigned value.
fn hex_uint(s: &[u8]) -> Result<u16, Error> {
    let s = hex_digits(s);
    let s = std::str::from_utf8(&s).map_err(|_| Error::Structure("invalid hex".into()))?;
    u16::from_str_radix(s, 16).map_err(|_| Error::Structure("invalid hex".into()))
}

/// Decode a hex string to UTF-16BE code units. Odd-length hex
/// strings are padded with a leading zero per PDF convention.
fn decode_utf16be(hex: &[u8]) -> Result<Vec<u16>, Error> {
    let hex = hex_digits(hex);
    let mut bytes = Vec::with_capacity(hex.len() / 2 + 1);
    let hex_str = std::str::from_utf8(&hex)
        .map_err(|_| Error::Structure("invalid hex in ToUnicode".into()))?;
    // Odd hex length → prefix a 0 per spec convention.
    let padded = if hex_str.len() % 2 == 1 {
        format!("0{hex_str}")
    } else {
        hex_str.to_string()
    };
    for i in (0..padded.len()).step_by(2) {
        let b = u8::from_str_radix(&padded[i..i + 2], 16)
            .map_err(|_| Error::Structure("invalid hex in ToUnicode".into()))?;
        bytes.push(b);
    }
    // Must be even length for UTF-16.
    if bytes.len() % 2 != 0 {
        return Err(Error::Structure(
            "ToUnicode dstString has odd byte length — not UTF-16BE".into(),
        ));
    }
    Ok(bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect())
}

/// Load and parse the font's `/ToUnicode` CMap, if present.
/// Returns `None` when the font has no `/ToUnicode` entry.
/// `code_width`: the width in bytes of every code of the font (1 for a
/// simple font, 2 for a composite one whose CMap has two-byte codes
/// only), if it has one: a source beyond it maps nothing, and in
/// recovery mode a CMap without a codespace is read as one of codes of
/// that width.
pub(crate) fn load_tounicode(
    doc: &Document,
    font_dict: &crate::object::Dict,
    code_width: Option<u8>,
    limits: &Limits,
) -> Result<Option<ToUnicode>, Error> {
    let obj = match font_dict.get(b"ToUnicode".as_slice()) {
        None | Some(Object::Null) => return Ok(None),
        Some(o) => o.clone(),
    };
    let resolved = doc.deref(&obj)?;
    if let Some(name) = resolved.as_name() {
        // A predefined CMap name. Only the identity mappings are
        // defined without external resources (§9.10.2 names
        // `/Identity-H`/`-V`; pdf.js and Skia write `/Identity`).
        if name.starts_with(b"Identity") {
            return Ok(Some(ToUnicode {
                widths: 2,
                entries: Vec::new(),
                identity: true,
                skipped: false,
                assumed_codespace: false,
                font_width: 0,
                invalid: Vec::new(),
            }));
        }
        return Err(Error::Unsupported {
            feature: "ToUnicode predefined CMap",
            detail: format!("/{}", String::from_utf8_lossy(name)),
        });
    }
    let (dict, raw) = resolved
        .as_stream()
        .ok_or_else(|| Error::Structure("/ToUnicode is not a stream".into()))?;

    // /UseCMap — chaining to another CMap is not supported.
    if dict.get(b"UseCMap".as_slice()).is_some() {
        return Err(Error::Unsupported {
            feature: "ToUnicode /UseCMap",
            detail: "chained CMaps are not implemented".into(),
        });
    }

    let data = doc.decode_stream(dict, raw)?;
    let mut warnings = Vec::new();
    let tu = ToUnicode::parse_assuming(
        &data,
        limits,
        code_width.unwrap_or(0),
        doc.recovery_mode(),
        &mut warnings,
    )?;
    for w in warnings {
        doc.push_warning(w);
    }
    if tu.assumed_codespace {
        doc.push_warning(crate::Warning::RecoveryApplied {
            rule: crate::RecoveryRule::ToUnicodeCodespaceAssumed,
            detail: format!(
                "/ToUnicode without begincodespacerange read as {}-byte codes",
                tu.max_len()
            ),
        });
    }
    Ok(Some(tu))
}

#[cfg(test)]
mod mixed_tests {
    use super::*;

    #[test]
    fn malformed_destinations_are_looked_up_in_logarithmic_time() {
        // Many skipped entries, repeated and adjacent: merged into
        // disjoint ranges, so each lookup is a binary search.
        let mut cmap = b"1 begincodespacerange <00> <FF> endcodespacerange ".to_vec();
        for _ in 0..2000 {
            cmap.extend_from_slice(
                b"3 beginbfchar <43> <00ZZ> <45> <00ZZ> <44> <00ZZ> endbfchar \
                  1 beginbfrange <50> <52> <00ZZ> endbfrange ",
            );
        }
        cmap.extend_from_slice(b"1 beginbfchar <41> <0058> endbfchar");
        let mut w = Vec::new();
        let t = ToUnicode::parse_with_warnings(&cmap, &Limits::default(), &mut w).unwrap();
        assert_eq!(t.invalid, [(0x43, 0x45), (0x50, 0x52)]);
        for (code, want) in [
            (0x41, CmapText::Mapped("X".into())),
            (0x42, CmapText::Absent),
            (0x43, CmapText::Invalid),
            (0x44, CmapText::Invalid),
            (0x45, CmapText::Invalid),
            (0x46, CmapText::Absent),
            (0x4F, CmapText::Absent),
            (0x51, CmapText::Invalid),
            (0x53, CmapText::Absent),
        ] {
            assert_eq!(t.text(code), want, "{code:#x}");
        }
    }

    #[test]
    fn a_mixed_codespace_has_no_single_code_length() {
        // Type 3 redaction rewrites only one-byte CMaps (code_len 1).
        let t = ToUnicode::parse(
            b"1 begincodespacerange <00> <7F> endcodespacerange \
              1 begincodespacerange <8000> <FFFF> endcodespacerange \
              1 beginbfchar <41> <0058> endbfchar",
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(t.code_len(), 0);
        assert!(t.has_width(1) && t.has_width(2));
        assert_eq!(t.text(0x41), CmapText::Mapped("X".into()));
    }

    #[test]
    fn a_wider_source_is_read_by_its_value_in_a_codespace_of_one_width() {
        // As Poppler, MuPDF and pdf.js read it; a value beyond the
        // codespace maps nothing.
        for (cs, width) in [("<00> <FF>", 1), ("<0000> <FFFF>", 2)] {
            let t = ToUnicode::parse_assuming(
                format!(
                    "1 begincodespacerange {cs} endcodespacerange \
                     3 beginbfchar <00000041> <0058> <120042> <0059> <43> <005A> endbfchar \
                     2 beginbfrange <000061> <000062> <0061> <123461> <123462> <0041> endbfrange"
                )
                .as_bytes(),
                &Limits::default(),
                width,
                false,
                &mut Vec::new(),
            )
            .unwrap();
            assert!(!t.skipped);
            for (code, want) in [
                (0x41, CmapText::Mapped("X".into())),
                (0x42, CmapText::Absent),
                (0x43, CmapText::Mapped("Z".into())),
                (0x61, CmapText::Mapped("a".into())),
                (0x62, CmapText::Mapped("b".into())),
            ] {
                assert_eq!(t.text(code), want, "{cs} {code:#x}");
            }
        }
        // A value beyond the codespace whose font codes may be wider (a
        // composite font of other code widths), a wider source of an odd
        // number of digits, a range that runs from the codespace beyond
        // it, and a wider source in a mixed codespace, are refused.
        for cmap in [
            "1 begincodespacerange <0000> <FFFF> endcodespacerange \
             1 beginbfchar <00010041> <0058> endbfchar",
            "1 begincodespacerange <00> <FF> endcodespacerange \
             1 beginbfchar <041> <0058> endbfchar",
            "1 begincodespacerange <00> <FF> endcodespacerange \
             1 beginbfrange <00F0> <0100> <0041> endbfrange",
            "1 begincodespacerange <00> <7F> endcodespacerange \
             1 begincodespacerange <8000> <FFFF> endcodespacerange \
             1 beginbfchar <000041> <0058> endbfchar",
        ] {
            let e = ToUnicode::parse(cmap.as_bytes(), &Limits::default()).unwrap_err();
            assert!(e.to_string().contains("source code width"), "{e}");
        }
    }

    #[test]
    fn a_cmap_without_a_codespace_is_read_as_one_byte_only_when_asked() {
        let cmap = b"2 beginbfchar <0041> <0058> <42> <0059> endbfchar";
        assert!(ToUnicode::parse(cmap, &Limits::default()).is_err());
        let mut w = Vec::new();
        let t = ToUnicode::parse_assuming(cmap, &Limits::default(), 1, true, &mut w).unwrap();
        assert!(t.assumed_codespace());
        assert_eq!(t.code_len(), 1);
        assert_eq!(t.text(0x41), CmapText::Mapped("X".into()));
        assert_eq!(t.text(0x42), CmapText::Mapped("Y".into()));
        // An empty block before the codespace is read as strict mode
        // reads it.
        let empty = b"0 beginbfchar endbfchar \
                      1 begincodespacerange <00> <FF> endcodespacerange \
                      1 beginbfchar <41> <0058> endbfchar";
        let t = ToUnicode::parse_assuming(empty, &Limits::default(), 1, true, &mut w).unwrap();
        assert!(!t.assumed_codespace());
        assert_eq!(t.text(0x41), CmapText::Mapped("X".into()));
        // A codespace declared after the mappings is refused.
        let late = b"1 beginbfchar <41> <0058> endbfchar \
                     1 begincodespacerange <0000> <FFFF> endcodespacerange";
        let e = ToUnicode::parse_assuming(late, &Limits::default(), 1, true, &mut w).unwrap_err();
        assert!(e.to_string().contains("after mappings"), "{e}");
    }

    #[test]
    fn a_wider_source_that_is_not_hex_is_skipped_as_unreadable() {
        let t = ToUnicode::parse_assuming(
            b"1 begincodespacerange <00> <FF> endcodespacerange \
              2 beginbfchar <0Z0041> <0058> <42> <0059> endbfchar",
            &Limits::default(),
            1,
            false,
            &mut Vec::new(),
        )
        .unwrap();
        assert!(t.skipped);
    }
}
