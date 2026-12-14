//! A `/ToUnicode` CMap that does not define every code the font shows:
//! the codes it defines take its text; a code it does not define is read
//! as a font without a CMap reads it (glyph name, program, character
//! collection) — for simple fonts as Poppler, MuPDF and pdf.js read it;
//! for a composite font readers show nothing, and kasane-pdf reads the
//! program or collection as it does without a CMap. A mapping that
//! cannot be read is not replaced: the code of an entry whose
//! destination is malformed, or every code of a CMap that skipped an
//! entry whose source is.

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{extract_text, Document, ResolveKind, TextOptions};

/// A ToUnicode CMap with a 1-byte codespace and these `bfchar` lines.
fn cmap(bfchar: &[&str]) -> Vec<u8> {
    let body = format!(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         1 begincodespacerange\n<00> <FF>\nendcodespacerange\n\
         {} beginbfchar\n{}\nendbfchar\nendcmap\nend end\n",
        bfchar.len(),
        bfchar.join("\n")
    );
    stream_obj("", body.as_bytes())
}

/// One page showing `shown` with font object 5 (`font`), whose
/// `/ToUnicode` is object 6 (`tounicode`); `extra` objects are added.
fn page(font: &str, tounicode: Vec<u8>, shown: &str, extra: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let content = format!("BT /F1 12 Tf 10 10 Td {shown} Tj ET");
    let mut o = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] \
              /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", content.as_bytes())),
        (5, font.as_bytes().to_vec()),
        (6, tounicode),
    ];
    o.extend(extra.iter().cloned());
    build_pdf(&o)
}

/// Each shown code's text and how it was resolved.
fn text(pdf: &[u8]) -> Vec<(Option<String>, ResolveKind)> {
    let d = Document::from_bytes(pdf).unwrap();
    let t = extract_text(&d, &d.pages()[0], &TextOptions::new()).unwrap();
    t.chars
        .into_iter()
        .map(|c| (c.unicode, c.resolved_via))
        .collect()
}

fn s(x: &str) -> Option<String> {
    Some(x.to_string())
}

const TYPE3: &str = "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] \
     /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /a 7 0 R /b 7 0 R >> \
     /Encoding << /Type /Encoding /Differences [97 /a /b] >> \
     /FirstChar 97 /LastChar 98 /Widths [500 500] /Resources << >> /ToUnicode 6 0 R >>";

fn type3(tounicode: Vec<u8>) -> Vec<u8> {
    page(
        TYPE3,
        tounicode,
        "(ab)",
        &[(7, stream_obj("", b"500 0 d0"))],
    )
}

#[test]
fn a_type3_code_the_cmap_does_not_define_reads_its_glyph_name() {
    assert_eq!(
        text(&type3(cmap(&["<61> <0058>"]))),
        [
            (s("X"), ResolveKind::ToUnicode),
            (s("b"), ResolveKind::EncodingFallback)
        ]
    );
}

#[test]
fn a_standard_type1_code_the_cmap_does_not_define_reads_its_encoding() {
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica \
                /Encoding /WinAnsiEncoding /ToUnicode 6 0 R >>";
    assert_eq!(
        text(&page(font, cmap(&["<41> <005A>"]), "(AB)", &[])),
        [
            (s("Z"), ResolveKind::ToUnicode),
            (s("B"), ResolveKind::EncodingFallback)
        ]
    );
}

#[test]
fn a_truetype_code_the_cmap_does_not_define_reads_its_encoding() {
    let font = "<< /Type /Font /Subtype /TrueType /BaseFont /Arial \
                /Encoding /WinAnsiEncoding /FirstChar 65 /LastChar 66 /Widths [667 667] \
                /FontDescriptor 8 0 R /ToUnicode 6 0 R >>";
    let descriptor = b"<< /Type /FontDescriptor /FontName /Arial /Flags 32 \
          /FontBBox [-665 -325 2000 1006] /ItalicAngle 0 /Ascent 905 /Descent -212 \
          /CapHeight 716 /StemV 80 >>"
        .to_vec();
    assert_eq!(
        text(&page(
            font,
            cmap(&["<41> <005A>"]),
            "(AB)",
            &[(8, descriptor)]
        )),
        [
            (s("Z"), ResolveKind::ToUnicode),
            (s("B"), ResolveKind::EncodingFallback)
        ]
    );
}

#[test]
fn an_empty_mapping_is_the_cmap_s_text() {
    // A mapping to the empty string is a mapping (§9.10.3), not a gap.
    // Poppler reads it so; MuPDF falls back to the glyph name.
    assert_eq!(
        text(&type3(cmap(&["<61> <>", "<62> <0059>"]))),
        [
            (s(""), ResolveKind::ToUnicode),
            (s("Y"), ResolveKind::ToUnicode)
        ]
    );
}

#[test]
fn a_mapping_that_cannot_be_read_is_not_replaced() {
    // <62> maps to a lone surrogate: the CMap defines the code, its text
    // is unreadable, and the glyph name does not stand in for it.
    assert_eq!(
        text(&type3(cmap(&["<61> <0058>", "<62> <D800>"]))),
        [
            (s("X"), ResolveKind::ToUnicode),
            (None, ResolveKind::Unresolved)
        ]
    );
}

#[test]
fn a_cmap_that_skipped_an_entry_decides_every_code() {
    // The second entry's source code cannot be read: which code it maps
    // is unknown, so no code of this CMap falls back.
    assert_eq!(
        text(&type3(cmap(&["<61> <0058>", "<6Z> <0059>"]))),
        [
            (s("X"), ResolveKind::ToUnicode),
            (None, ResolveKind::Unresolved)
        ]
    );
}

#[test]
fn an_entry_with_a_malformed_destination_decides_only_its_code() {
    // The source of the second entry is known: that code stays
    // unresolved, the others fall back (readers fall back for it too;
    // kasane-pdf does not replace a mapping it cannot read).
    assert_eq!(
        text(&type3(cmap(&["<61> <0058>", "<62> <00ZZ>"]))),
        [
            (s("X"), ResolveKind::ToUnicode),
            (None, ResolveKind::Unresolved)
        ]
    );
    assert_eq!(
        text(&type3(cmap(&["<61> <0058>", "<63> <00ZZ>"]))),
        [
            (s("X"), ResolveKind::ToUnicode),
            (s("b"), ResolveKind::EncodingFallback)
        ]
    );
}

#[test]
fn a_complete_cmap_is_used_as_before() {
    assert_eq!(
        text(&type3(cmap(&["<61> <0058>", "<62> <0059>"]))),
        [
            (s("X"), ResolveKind::ToUnicode),
            (s("Y"), ResolveKind::ToUnicode)
        ]
    );
}

#[cfg(feature = "cjk-fallback")]
#[test]
fn a_cid_code_the_cmap_does_not_define_reads_its_character_collection() {
    // Adobe-Japan1 CID 34 is "A", CID 35 "B" (Identity-H: code = CID).
    let font = "<< /Type /Font /Subtype /Type0 /BaseFont /KozMinPr6N-Regular \
                /Encoding /Identity-H /DescendantFonts [7 0 R] /ToUnicode 6 0 R >>";
    let cid = b"<< /Type /Font /Subtype /CIDFontType0 /BaseFont /KozMinPr6N-Regular \
          /CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) /Supplement 6 >> \
          /FontDescriptor 8 0 R /DW 1000 >>"
        .to_vec();
    let descriptor = b"<< /Type /FontDescriptor /FontName /KozMinPr6N-Regular /Flags 6 \
          /FontBBox [0 -120 1000 880] /ItalicAngle 0 /Ascent 880 /Descent -120 \
          /CapHeight 740 /StemV 80 >>"
        .to_vec();
    let body = "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
                1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n\
                1 beginbfchar\n<0022> <005A>\nendbfchar\nendcmap\nend end\n";
    assert_eq!(
        text(&page(
            font,
            stream_obj("", body.as_bytes()),
            "<00220023>",
            &[(7, cid), (8, descriptor)]
        )),
        [
            (s("Z"), ResolveKind::ToUnicode),
            (s("B"), ResolveKind::CharacterCollection)
        ]
    );
}
