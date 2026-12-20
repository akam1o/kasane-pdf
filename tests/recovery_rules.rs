//! Strict mode versus recovery mode on malformed input: what §7.3.10
//! makes exact in both (undefined references), what is closed with a
//! warning in both (open blocks at the end of a content stream), and
//! what only `Document::from_bytes_recovering` reinterprets, each time
//! recorded as `Warning::RecoveryApplied`.

mod common;

use common::{build_pdf, jbig2_8x2, stream_obj, unhex, JPEG_40X20};
use kasane_pdf::{
    extract_text, render_page, Document, Error, Limits, OpenOptions, RecoveryRule, RenderOptions,
    RenderedPage, TextOptions, Warning,
};

fn page(content: &[u8], page_extra: &str, extra: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> \
                 /Contents 4 0 R {page_extra} >>"
            )
            .into_bytes(),
        ),
        (4, stream_obj("", content)),
    ];
    objs.extend(extra.iter().cloned());
    build_pdf(&objs)
}

fn px(r: &RenderedPage, x: u32, y: u32) -> (u8, u8, u8) {
    let i = y as usize * r.stride() + x as usize * 4;
    let p = &r.pixels()[i..i + 4];
    (p[0], p[1], p[2])
}

fn render(doc: &Document) -> Result<RenderedPage, Error> {
    render_page(doc, &doc.pages()[0], &RenderOptions::default())
}

fn recovery_rules(doc: &Document) -> Vec<RecoveryRule> {
    doc.take_warnings()
        .into_iter()
        .filter_map(|w| match w {
            Warning::RecoveryApplied { rule, .. } => Some(rule),
            _ => None,
        })
        .collect()
}

#[test]
fn undefined_reference_is_null_in_strict_mode_and_recorded_once() {
    // /Annots [9 0 R 9 0 R]: object 9 does not exist. §7.3.10: null,
    // i.e. no annotation — the page renders; the reference is recorded
    // once however often it is resolved.
    let pdf = page(b"0 0 1 rg 0 0 100 100 re f", "/Annots [9 0 R 9 0 R]", &[]);
    let doc = Document::from_bytes(&pdf).unwrap();
    assert!(!doc.recovery_mode());
    let r = render(&doc).unwrap();
    assert_eq!(px(&r, 50, 50), (0, 0, 255));
    let w = doc.take_warnings();
    assert_eq!(
        w.iter()
            .filter(
                |w| matches!(w, Warning::UndefinedReference { reference } if reference.number == 9)
            )
            .count(),
        1,
        "{w:?}"
    );
}

#[test]
fn reference_to_a_freed_object_is_undefined() {
    // The same object number at a different generation is a different
    // object: (5, 1) is undefined when only (5, 0) exists.
    let pdf = page(
        b"",
        "/Annots [5 1 R]",
        &[(
            5,
            b"<< /Type /Annot /Subtype /Square /Rect [0 0 10 10] >>".to_vec(),
        )],
    );
    let doc = Document::from_bytes(&pdf).unwrap();
    render(&doc).unwrap();
    assert!(doc.take_warnings().iter().any(
        |w| matches!(w, Warning::UndefinedReference { reference } if reference.generation == 1)
    ));
}

#[test]
fn stray_restore_is_an_error_in_strict_mode_and_ignored_in_recovery() {
    let pdf = page(b"Q 1 0 0 rg 0 0 100 100 re f", "", &[]);
    let strict = Document::from_bytes(&pdf).unwrap();
    let e = strict.page_operations(&strict.pages()[0]).unwrap_err();
    assert!(matches!(e, Error::Structure(_)), "{e:?}");
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    assert!(rec.recovery_mode());
    assert!(
        rec.recovery().is_none(),
        "the xref was fine; only the content rules apply"
    );
    let r = render(&rec).unwrap();
    assert_eq!(px(&r, 50, 50), (255, 0, 0));
    assert_eq!(
        recovery_rules(&rec),
        vec![RecoveryRule::IgnoredRestoreWithoutSave]
    );
}

#[test]
fn unknown_operator_is_an_error_in_strict_mode_and_dropped_in_recovery() {
    let pdf = page(b"1 2 frobnicate 0 1 0 rg 0 0 100 100 re f", "", &[]);
    let strict = Document::from_bytes(&pdf).unwrap();
    assert!(matches!(
        strict.page_operations(&strict.pages()[0]),
        Err(Error::Parse(_))
    ));
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let r = render(&rec).unwrap();
    assert_eq!(px(&r, 50, 50), (0, 255, 0));
    assert_eq!(
        recovery_rules(&rec),
        vec![RecoveryRule::IgnoredUnknownOperator]
    );
}

/// The rule recorded for an operator with the wrong number of operands
/// (R1).
fn wrong_count(rules: &[RecoveryRule]) -> usize {
    rules
        .iter()
        .filter(|r| **r == RecoveryRule::IgnoredWrongOperandCount)
        .count()
}

/// R1: a fixed-arity operator that does not open or close a block,
/// given too few or too many operands, is an error in strict mode. In
/// recovery mode it is kept, uninterpreted, as `Operation::Unknown`
/// with all its operands — Poppler uses the last operands and MuPDF the
/// first (or zeros for missing ones), so no reading is shared — and the
/// renderer skips it.
#[test]
fn wrong_operand_count_is_kept_uninterpreted_only_in_recovery() {
    for (bad, op, n) in [
        ("0 0 10 re", "re", 3),
        ("1 2 3 m", "m", 3),
        ("2 0 0 2 0 cm", "cm", 5),
        ("9 1 0 0 1 0 0 cm", "cm", 7),
        ("1 f", "f", 1),
        ("0 0 rg", "rg", 2),
        ("1 1 1 1 1 k", "k", 5),
        ("/GS1 /GS2 gs", "gs", 2),
        ("[3] d", "d", 1),
        ("1 2 w", "w", 2),
        ("1 W n", "W", 1),
        ("BT 12 Tf ET", "Tf", 1),
        ("BT 7 60 100 Td ET", "Td", 3),
        ("BT 1 (x) Tj ET", "Tj", 2),
        ("BT 1 (x) ' ET", "'", 2),
        ("BT 1 1 1 1 0 0 0 Tm ET", "Tm", 7),
        ("Do", "Do", 0),
        ("/A /B sh", "sh", 2),
        ("MP", "MP", 0),
        ("/T DP", "DP", 1),
        ("1 2 3 d0", "d0", 3),
    ] {
        let pdf = page(
            format!("{bad} 1 0 0 rg 0 0 100 100 re f").as_bytes(),
            "",
            &[],
        );
        let strict = Document::from_bytes(&pdf).unwrap();
        let e = strict.page_operations(&strict.pages()[0]).unwrap_err();
        assert!(
            e.to_string().contains("expects") && e.to_string().contains(&format!("found {n}")),
            "{bad}: {e}"
        );
        let rec = Document::from_bytes_recovering(&pdf).unwrap();
        let ops = rec
            .page_operations(&rec.pages()[0])
            .unwrap_or_else(|e| panic!("{bad}: {e}"));
        let kept: Vec<_> = ops
            .iter()
            .filter_map(|o| match o {
                kasane_pdf::Operation::Unknown { operator, operands } => {
                    Some((operator.clone(), operands.len()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            kept,
            vec![(op.as_bytes().to_vec(), n)],
            "{bad}: kept uninterpreted with its operands"
        );
        let _ = rec.take_warnings();
        let r = render(&rec).unwrap_or_else(|e| panic!("{bad}: {e}"));
        assert_eq!(px(&r, 50, 50), (255, 0, 0), "{bad}: the rest is drawn");
        assert_eq!(
            wrong_count(&recovery_rules(&rec)),
            1,
            "{bad}: recorded once"
        );
    }
}

/// Operators that open or close a block (`q Q BT ET BMC BDC EMC BX EX`)
/// are not recovered: dropping one would change the nesting of all
/// that follows. Neither are operands of the wrong type, or operands
/// left before an inline image or at the end of the stream.
#[test]
fn what_the_operand_count_rule_does_not_recover() {
    for bad in [
        "1 q 0 0 1 1 re f Q",
        "q 1 Q",
        "1 BT ET",
        "BT 1 ET",
        "1 /T BMC EMC",
        "/T BMC 1 EMC",
        "/T /P <<>> BDC EMC",
        "1 BX EX",
        "(a) 2 m",
        "/N 1 2 3 re",
        "BT /F1 (x) Tf ET",
        "1 2",
        "1 BI /W 1 /H 1 /BPC 8 /CS /G ID \u{0} EI",
    ] {
        let pdf = page(bad.as_bytes(), "", &[]);
        for recovering in [false, true] {
            let doc = if recovering {
                Document::from_bytes_recovering(&pdf)
            } else {
                Document::from_bytes(&pdf)
            }
            .unwrap();
            assert!(
                doc.page_operations(&doc.pages()[0]).is_err(),
                "{bad} (recovery {recovering}): parsed"
            );
            assert_eq!(wrong_count(&recovery_rules(&doc)), 0, "{bad}");
        }
    }
}

/// Inside `BX … EX` the same: strict mode still counts operands of a
/// known operator; recovery keeps the wrong one uninterpreted.
#[test]
fn wrong_operand_count_inside_a_compatibility_section() {
    let pdf = page(b"BX 0 0 10 re EX 1 0 0 rg 0 0 100 100 re f", "", &[]);
    let strict = Document::from_bytes(&pdf).unwrap();
    assert!(strict.page_operations(&strict.pages()[0]).is_err());
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let r = render(&rec).unwrap();
    assert_eq!(px(&r, 50, 50), (255, 0, 0));
    assert_eq!(wrong_count(&recovery_rules(&rec)), 1);
}

/// A page whose resources name form 10 `/Fm` (and 11 `/In`).
fn form_page(content: &[u8], forms: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
              /Resources << /XObject << /Fm 10 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", content)),
    ];
    objs.extend(forms.iter().cloned());
    build_pdf(&objs)
}

fn unclipped(rules: &[RecoveryRule]) -> usize {
    rules
        .iter()
        .filter(|r| format!("{r:?}") == "UnclippedFormWithoutBBox")
        .count()
}

/// R2: a form XObject without the required `/BBox` (Table 93) is an
/// error in strict mode. In recovery mode it is drawn unclipped (as
/// MuPDF does; Poppler draws nothing), recorded; a `/BBox` that is
/// present but not a rectangle stays an error in both modes.
#[test]
fn form_without_bbox_is_drawn_unclipped_only_in_recovery() {
    // The form paints the whole page blue; with any /BBox it would be
    // clipped to it. /Matrix still applies: the second form is moved
    // half a page right and paints only there.
    let whole = "/Type /XObject /Subtype /Form";
    for (name, dict, body, at, want) in [
        (
            "absent",
            whole.to_string(),
            "0 0 1 rg -1000 -1000 3000 3000 re f",
            (10, 50),
            (0, 0, 255),
        ),
        (
            "null",
            format!("{whole} /BBox null"),
            "0 0 1 rg -1000 -1000 3000 3000 re f",
            (10, 50),
            (0, 0, 255),
        ),
        (
            "with /Matrix",
            format!("{whole} /Matrix [1 0 0 1 50 0]"),
            "0 0 1 rg 0 0 50 100 re f",
            (75, 50),
            (0, 0, 255),
        ),
        (
            "with /Matrix, left half",
            format!("{whole} /Matrix [1 0 0 1 50 0]"),
            "0 0 1 rg 0 0 50 100 re f",
            (25, 50),
            (255, 255, 255),
        ),
    ] {
        let pdf = form_page(b"/Fm Do", &[(10, stream_obj(&dict, body.as_bytes()))]);
        let strict = Document::from_bytes(&pdf).unwrap();
        let e = render(&strict).unwrap_err();
        assert!(e.to_string().contains("no /BBox"), "{name}: {e}");
        let rec = Document::from_bytes_recovering(&pdf).unwrap();
        let r = render(&rec).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(px(&r, at.0, at.1), want, "{name}");
        assert_eq!(unclipped(&recovery_rules(&rec)), 1, "{name}: recorded once");
    }
    // Present but not a rectangle: an error in both modes (MuPDF does
    // not draw it either).
    for bad in ["[0 0 50]", "[0 0 (a) 50]", "/Box", "[0 0 1e400 50]"] {
        let pdf = form_page(
            b"/Fm Do",
            &[(
                10,
                stream_obj(
                    &format!("{whole} /BBox {bad}"),
                    b"0 0 1 rg 0 0 100 100 re f",
                ),
            )],
        );
        for recovering in [false, true] {
            let d = if recovering {
                Document::from_bytes_recovering(&pdf)
            } else {
                Document::from_bytes(&pdf)
            }
            .unwrap();
            assert!(
                render(&d).is_err(),
                "{bad} (recovery {recovering}) rendered"
            );
            assert_eq!(unclipped(&recovery_rules(&d)), 0, "{bad}");
        }
    }
    // Nested: a form without /BBox inside one with a /BBox is clipped
    // by the outer one.
    let pdf = form_page(
        b"/Fm Do",
        &[
            (
                10,
                stream_obj(
                    &format!(
                        "{whole} /BBox [0 0 50 100] /Resources << /XObject << /In 11 0 R >> >>"
                    ),
                    b"/In Do",
                ),
            ),
            (
                11,
                stream_obj(whole, b"0 0 1 rg -1000 -1000 3000 3000 re f"),
            ),
        ],
    );
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let r = render(&rec).unwrap();
    assert_eq!(
        (px(&r, 25, 50), px(&r, 75, 50)),
        ((0, 0, 255), (255, 255, 255))
    );
    assert_eq!(unclipped(&recovery_rules(&rec)), 1);
}

/// A page painting shading 10 (`/Sh`) over the whole page.
fn shading_page(shading: &str, more: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
              /Resources << /Shading << /Sh 10 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", b"/Sh sh")),
        (10, shading.as_bytes().to_vec()),
    ];
    objs.extend(more.iter().cloned());
    build_pdf(&objs)
}

fn rule_count(rules: &[RecoveryRule], name: &str) -> usize {
    rules.iter().filter(|r| format!("{r:?}") == name).count()
}

/// R3: a type 2 or 3 function takes one input (§7.10.3, §7.10.4); one
/// whose /Domain gives more is an error in strict mode. In recovery
/// mode the first input is used (as MuPDF does; Poppler draws nothing),
/// recorded.
#[test]
fn function_with_extra_inputs_uses_the_first_only_in_recovery() {
    let red_to_blue = "/C0 [1 0 0] /C1 [0 0 1] /N 1";
    for (name, func) in [
        ("type 2", format!("<< /FunctionType 2 /Domain [0 1 0 1] {red_to_blue} >>")),
        (
            "type 3",
            format!("<< /FunctionType 3 /Domain [0 1 0 1] /Functions [<< /FunctionType 2 /Domain [0 1] {red_to_blue} >>] /Bounds [] /Encode [0 1] >>"),
        ),
    ] {
        let pdf = shading_page(
            &format!("<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 100 0] /Function {func} /Extend [true true] >>"),
            &[],
        );
        let strict = Document::from_bytes(&pdf).unwrap();
        let e = render(&strict).unwrap_err();
        assert!(e.to_string().contains("takes exactly one input"), "{name}: {e}");
        let rec = Document::from_bytes_recovering(&pdf).unwrap();
        let r = render(&rec).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (left, right) = (px(&r, 2, 50), px(&r, 97, 50));
        assert!(left.0 > 200 && left.2 < 40 && right.2 > 200 && right.0 < 40, "{name}: {left:?} {right:?}");
        assert_eq!(rule_count(&recovery_rules(&rec), "FunctionExtraInputsIgnored"), 1, "{name}");
    }
}

/// R3: a shading whose function yields more outputs than its colour
/// space has components is an error in strict mode; recovery mode uses
/// the first ones (as MuPDF does). Fewer outputs stay an error in both
/// modes: no value is defined for the missing components (MuPDF fills
/// them with each function type's own defaults).
#[test]
fn shading_with_extra_outputs_is_truncated_only_in_recovery() {
    let sh = |cs: &str, c0: &str, c1: &str| {
        shading_page(
            &format!("<< /ShadingType 2 /ColorSpace /{cs} /Coords [0 0 100 0] /Function << /FunctionType 2 /Domain [0 1] /C0 {c0} /C1 {c1} /N 1 >> /Extend [true true] >>"),
            &[],
        )
    };
    // Gray from an RGB-sized function: the first output, 1 → 0.
    let pdf = sh("DeviceGray", "[1 0 0]", "[0 0 1]");
    let strict = Document::from_bytes(&pdf).unwrap();
    assert!(render(&strict)
        .unwrap_err()
        .to_string()
        .contains("outputs, colour space has 1"));
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let r = render(&rec).unwrap();
    assert!(
        px(&r, 2, 50).0 > 240 && px(&r, 97, 50).0 < 15,
        "{:?} {:?}",
        px(&r, 2, 50),
        px(&r, 97, 50)
    );
    assert_eq!(
        rule_count(&recovery_rules(&rec), "ShadingOutputsTruncated"),
        1
    );
    // Fewer outputs than components: an error in both modes.
    for (cs, c0, c1) in [
        ("DeviceRGB", "[1]", "[0]"),
        ("DeviceCMYK", "[1 0]", "[0 1]"),
    ] {
        let pdf = sh(cs, c0, c1);
        for recovering in [false, true] {
            let d = if recovering {
                Document::from_bytes_recovering(&pdf)
            } else {
                Document::from_bytes(&pdf)
            }
            .unwrap();
            assert!(
                render(&d).is_err(),
                "{cs} {c0} (recovery {recovering}) rendered"
            );
            assert_eq!(
                rule_count(&recovery_rules(&d), "ShadingOutputsTruncated"),
                0
            );
        }
    }
}

/// R3: an array of one-output functions longer than the colour space's
/// components keeps the first members, and the rest are never
/// evaluated. The third member here fails when evaluated (it pops more
/// than its one input). (Review: evaluating every member made the
/// array an amplifier.)
#[test]
fn extra_functions_of_an_array_are_not_evaluated() {
    let one = "<< /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >>";
    let fails = "11 0 R";
    let pdf = shading_page(
        &format!(
            "<< /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 100 0] /Function [{one} {one} {fails}] \
             /Extend [true true] >>"
        ),
        &[(11, stream_obj("/FunctionType 4 /Domain [0 1] /Range [0 1]", b"{ pop pop 0 }"))],
    );
    let strict = Document::from_bytes(&pdf).unwrap();
    assert!(render(&strict).is_err());
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let r = render(&rec).unwrap_or_else(|e| panic!("{e}"));
    assert!(px(&r, 2, 50).0 > 240 && px(&r, 97, 50).0 < 15);
    assert_eq!(
        rule_count(&recovery_rules(&rec), "ShadingOutputsTruncated"),
        1
    );
}

fn image_page(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut img = format!(
        "<< /Type /XObject /Subtype /Image {dict} /Length {} >>\nstream\n",
        data.len()
    )
    .into_bytes();
    img.extend_from_slice(data);
    img.extend_from_slice(b"\nendstream");
    build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
              /Resources << /XObject << /Im 10 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", b"q 100 0 0 100 0 0 cm /Im Do Q")),
        (10, img),
    ])
}

/// The page as a grid of `w` × `h` cells, `#` where a cell's centre is
/// dark, `.` where it is light.
fn cells(r: &RenderedPage, w: u32, h: u32) -> String {
    (0..h)
        .map(|j| {
            (0..w)
                .map(|i| {
                    let p = px(r, (i * 2 + 1) * 50 / w, (j * 2 + 1) * 50 / h);
                    if (p.0 as u32 + p.1 as u32 + p.2 as u32) < 384 {
                        '#'
                    } else {
                        '.'
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// R4: an image whose JBIG2 page or JPEG frame is not the size its
/// dictionary says is an error in strict mode. Poppler and MuPDF both
/// decode the codestream and read its samples, in order, as rows of the
/// dictionary's size; recovery mode does the same when the codestream
/// holds enough of them (recorded, and reported as an approximation).
/// With too few, they disagree (Poppler pads white, MuPDF black): an
/// error in both modes.
#[test]
fn image_codestream_of_another_size_is_read_in_the_dictionary_size_only_in_recovery() {
    let jb = jbig2_8x2();
    for (w, h, want) in [
        (16, 1, "....####....####"),
        (4, 2, "..../...."),
        (8, 1, "....####"),
    ] {
        let pdf = image_page(
            &format!("/Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode"),
            &jb,
        );
        let strict = Document::from_bytes(&pdf).unwrap();
        assert!(
            render(&strict)
                .unwrap_err()
                .to_string()
                .contains("JBIG2 page is 8x2"),
            "{w}x{h}"
        );
        let rec = Document::from_bytes_recovering(&pdf).unwrap();
        let r = render(&rec).unwrap_or_else(|e| panic!("{w}x{h}: {e}"));
        assert_eq!(cells(&r, w, h), want, "{w}x{h}");
        assert_eq!(
            rule_count(&recovery_rules(&rec), "ImageSamplesReadAtDictionarySize"),
            1,
            "{w}x{h}"
        );
        assert!(
            !r.image_approximations().is_empty(),
            "{w}x{h}: not reported as an approximation"
        );
    }
    let jpeg = unhex(JPEG_40X20);
    // 20 × 10 from 40 × 20: each dictionary row is half a frame row —
    // red, then blue, alternately.
    let pdf = image_page(
        "/Width 20 /Height 10 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
        &jpeg,
    );
    let strict = Document::from_bytes(&pdf).unwrap();
    assert!(render(&strict)
        .unwrap_err()
        .to_string()
        .contains("JPEG frame is 40x20"));
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let r = render(&rec).unwrap();
    let (top, second) = (px(&r, 50, 5), px(&r, 50, 15));
    assert!(
        top.0 > 200 && top.2 < 60 && second.2 > 200 && second.0 < 60,
        "{top:?} {second:?}"
    );
    assert_eq!(
        rule_count(&recovery_rules(&rec), "ImageSamplesReadAtDictionarySize"),
        1
    );
    // Too few samples for the dictionary: an error in both modes.
    for pdf in [
        image_page(
            "/Width 8 /Height 4 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode",
            &jb,
        ),
        image_page(
            "/Width 2 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode",
            &jb,
        ),
        image_page(
            "/Width 80 /Height 40 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
            &jpeg,
        ),
    ] {
        for recovering in [false, true] {
            let d = if recovering {
                Document::from_bytes_recovering(&pdf)
            } else {
                Document::from_bytes(&pdf)
            }
            .unwrap();
            assert!(render(&d).is_err(), "recovery {recovering}: rendered");
            assert_eq!(
                rule_count(&recovery_rules(&d), "ImageSamplesReadAtDictionarySize"),
                0
            );
        }
    }
}

/// R4 boundaries: every dictionary size up to 24 × 24 over the 8 × 2
/// JBIG2 page and the 40 × 20 JPEG frame. Recovery renders exactly
/// when the codestream holds the samples the dictionary needs (whole
/// bytes per JBIG2 row), and records the rule exactly when the sizes
/// differ; strict mode renders only the codestream's own size. A
/// dictionary beyond the image limits stays a limit error.
#[test]
fn image_codestream_size_boundaries() {
    let jb = jbig2_8x2();
    let jpeg = unhex(JPEG_40X20);
    for w in 1..=24u32 {
        for h in 1..=24u32 {
            for (kind, dict, data, own, enough) in [
                (
                    "JBIG2",
                    format!("/Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode"),
                    &jb,
                    (8, 2),
                    w.div_ceil(8) * h <= 2,
                ),
                (
                    "JPEG",
                    format!("/Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode"),
                    &jpeg,
                    (40, 20),
                    w * h <= 40 * 20,
                ),
            ] {
                let pdf = image_page(&dict, data);
                let same = (w, h) == own;
                let strict = Document::from_bytes(&pdf).unwrap();
                assert_eq!(render(&strict).is_ok(), same, "{kind} {w}x{h} strict");
                let rec = Document::from_bytes_recovering(&pdf).unwrap();
                assert_eq!(render(&rec).is_ok(), enough, "{kind} {w}x{h} recovery");
                let n = rule_count(&recovery_rules(&rec), "ImageSamplesReadAtDictionarySize");
                assert_eq!(n, usize::from(enough && !same), "{kind} {w}x{h} rule");
            }
        }
    }
    for dict in [
        "/Width 1 /Height 400000000 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode",
        "/Width 400000000 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
    ] {
        let pdf = image_page(dict, if dict.contains("JBIG2") { &jb } else { &jpeg });
        let rec = Document::from_bytes_recovering(&pdf).unwrap();
        let e = render(&rec).unwrap_err();
        assert!(matches!(e, Error::LimitExceeded { .. }), "{dict}: {e}");
    }
}

fn render_with(pdf: &[u8], limits: Limits) -> Result<RenderedPage, Error> {
    let d = Document::open(
        pdf,
        &OpenOptions::new()
            .with_limits(limits.clone())
            .with_recovery(true),
    )?;
    render_page(
        &d,
        &d.pages()[0],
        &RenderOptions::default().with_limits(limits),
    )
}

/// R4 (review): the JPEG frame recovery decodes is not the image the
/// dictionary was checked against, so it is checked against
/// `max_image_bytes` itself, before anything is decoded.
#[test]
fn recovered_jpeg_frame_is_held_to_the_byte_limit() {
    let jpeg = unhex(JPEG_40X20);
    let pdf = image_page(
        "/Width 20 /Height 10 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
        &jpeg,
    );
    // The frame (no subsampling) is counted as 5 × 40 × 24 × 3 = 14400
    // bytes for its planes padded to whole MCUs (with coefficients and
    // rows in flight), 960 for a conversion line and 2400 of output:
    // 17760. The dictionary's image is 600.
    let limits = |bytes| {
        let mut l = Limits::default();
        l.max_image_bytes = bytes;
        l
    };
    let e = render_with(&pdf, limits(17_000)).unwrap_err();
    assert!(
        matches!(
            e,
            Error::LimitExceeded {
                limit: "max_image_bytes",
                ..
            }
        ),
        "{e}"
    );
    render_with(&pdf, limits(18_000)).unwrap();
    // The same frame header with its first component sampled 2 × 2:
    // MCUs of 16 × 16, 5 × 48 × 32 × 3 + 2304 + 2400 = 27744. Refused before
    // the (now inconsistent) scan is decoded.
    let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    assert_eq!(jpeg[sof + 9], 3, "three components");
    let mut sub = jpeg.clone();
    sub[sof + 11] = 0x22;
    let pdf_sub = image_page(
        "/Width 20 /Height 10 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
        &sub,
    );
    let e = render_with(&pdf_sub, limits(18_000)).unwrap_err();
    assert!(
        matches!(
            e,
            Error::LimitExceeded {
                limit: "max_image_bytes",
                ..
            }
        ),
        "{e}"
    );
    // A frame of another precision than 8 bits is not recovered.
    let mut p12 = jpeg.clone();
    p12[sof + 4] = 12;
    let pdf12 = image_page(
        "/Width 20 /Height 10 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
        &p12,
    );
    let rec = Document::from_bytes_recovering(&pdf12).unwrap();
    assert!(render(&rec).is_err());
    assert_eq!(
        rule_count(&recovery_rules(&rec), "ImageSamplesReadAtDictionarySize"),
        0
    );
    // A dictionary size whose byte count overflows: an error, not a
    // panic, under limits that let it through.
    let pdf = image_page(
        "/Width 4294967295 /Height 4294967295 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
        &jpeg,
    );
    let mut all = Limits::default();
    all.max_image_dimension = u32::MAX;
    all.max_image_total_samples = u64::MAX;
    all.max_image_bytes = u64::MAX;
    assert!(render_with(&pdf, all).is_err());
}

/// R4 (review): a soft mask is read from a JPEG frame of another size
/// only when the frame has the mask's layout (one component); an RGB
/// frame is not read as grey.
#[test]
fn recovered_jpeg_soft_mask_needs_one_component() {
    let jpeg = unhex(JPEG_40X20);
    let mut smask = format!(
        "<< /Type /XObject /Subtype /Image /Width 20 /Height 10 /ColorSpace /DeviceGray \
         /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
        jpeg.len()
    )
    .into_bytes();
    smask.extend_from_slice(&jpeg);
    smask.extend_from_slice(b"\nendstream");
    let pdf = build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
              /Resources << /XObject << /Im 10 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", b"q 100 0 0 100 0 0 cm /Im Do Q")),
        (
            10,
            stream_obj(
                "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray \
                 /BitsPerComponent 8 /SMask 11 0 R",
                &[0],
            ),
        ),
        (11, smask),
    ]);
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let e = render(&rec).unwrap_err();
    assert!(
        e.to_string().contains("not laid out as the dictionary's"),
        "{e}"
    );
    assert_eq!(
        rule_count(&recovery_rules(&rec), "ImageSamplesReadAtDictionarySize"),
        0
    );
}

/// R4 (review): a JBIG2 page whose width is not a whole number of bytes
/// has row padding of no established value (here a black page, 5 × 2).
/// Rows of another width would draw it: an error in both modes. Fewer
/// rows of the same width read no padding and are recovered.
#[test]
fn recovered_jbig2_never_reads_row_padding() {
    let be = |v: u32| v.to_be_bytes();
    let mut info = [be(5), be(2), be(0), be(0)].concat();
    info.extend_from_slice(&[0x04, 0, 0]); // default pixel 1 (black)
    let mut jb = be(0).to_vec();
    jb.extend_from_slice(&[48, 0, 1]);
    jb.extend_from_slice(&be(info.len() as u32));
    jb.extend_from_slice(&info);
    let page = |w: u32, h: u32| {
        image_page(
            &format!("/Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode"),
            &jb,
        )
    };
    assert_eq!(
        cells(
            &render(&Document::from_bytes(&page(5, 2)).unwrap()).unwrap(),
            5,
            2
        ),
        "#####/#####"
    );
    for recovering in [false, true] {
        let d = if recovering {
            Document::from_bytes_recovering(&page(16, 1))
        } else {
            Document::from_bytes(&page(16, 1))
        }
        .unwrap();
        assert!(render(&d).is_err(), "16x1 (recovery {recovering}) rendered");
    }
    let rec = Document::from_bytes_recovering(&page(5, 1)).unwrap();
    assert_eq!(cells(&render(&rec).unwrap(), 5, 1), "#####");
    assert_eq!(
        rule_count(&recovery_rules(&rec), "ImageSamplesReadAtDictionarySize"),
        1
    );
}

#[test]
fn operator_inside_a_path_object_is_applied_only_in_recovery() {
    // `rg` between `re` and `f`: §8.2 Figure 9 forbids it; every major
    // reader applies it before painting. Strict refuses; recovery
    // paints the rectangle blue and records the rule.
    let pdf = page(b"1 0 0 rg 0 0 100 100 re 0 0 1 rg f", "", &[]);
    let strict = Document::from_bytes(&pdf).unwrap();
    let e = render(&strict).unwrap_err();
    assert!(
        matches!(e, Error::Structure(ref m) if m.contains("path object")),
        "{e:?}"
    );
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let r = render(&rec).unwrap();
    assert_eq!(px(&r, 50, 50), (0, 0, 255));
    assert_eq!(
        recovery_rules(&rec),
        vec![RecoveryRule::OperatorInsidePathObject]
    );
}

#[test]
fn missing_mediabox_is_refused_strictly_and_defaulted_in_recovery() {
    let pdf = build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
        ),
        (4, stream_obj("", b"0 0 1 rg 0 0 612 792 re f")),
    ]);
    let e = Document::from_bytes(&pdf).unwrap_err();
    assert!(
        matches!(e, Error::Structure(ref m) if m.contains("MediaBox")),
        "{e:?}"
    );
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let mb = rec.pages()[0].media_box();
    assert_eq!((mb.urx, mb.ury), (612.0, 792.0));
    assert_eq!(recovery_rules(&rec), vec![RecoveryRule::MediaBoxDefault]);
    let r = render(&rec).unwrap();
    assert_eq!((r.width(), r.height()), (612, 792));
}

#[test]
fn invalid_annotation_entries_are_skipped_only_in_recovery() {
    let pdf = page(b"0 0 1 rg 0 0 100 100 re f", "/Annots [42]", &[]);
    let strict = Document::from_bytes(&pdf).unwrap();
    assert!(matches!(render(&strict), Err(Error::Structure(_))));
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let r = render(&rec).unwrap();
    assert_eq!(px(&r, 50, 50), (0, 0, 255));
    assert_eq!(
        recovery_rules(&rec),
        vec![RecoveryRule::IgnoredInvalidAnnotation]
    );
}

#[test]
fn unknown_rendering_intent_is_a_warning_in_both_modes() {
    let pdf = page(b"/Custom ri 0 0 1 rg 0 0 100 100 re f", "", &[]);
    let doc = Document::from_bytes(&pdf).unwrap();
    let r = render(&doc).unwrap();
    assert_eq!(px(&r, 50, 50), (0, 0, 255));
    let w = doc.take_warnings();
    assert!(
        matches!(&w[..], [Warning::UnknownRenderingIntent { name }] if name == "Custom"),
        "{w:?}"
    );
}

#[test]
fn recovery_mode_adds_nothing_to_a_conforming_file() {
    let pdf = page(b"q 0 0 1 rg 0 0 100 100 re f Q", "", &[]);
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    render(&rec).unwrap();
    assert!(rec.take_warnings().is_empty());
    assert!(rec.recovery().is_none());
}

#[test]
fn degenerate_page_boxes_are_replaced_only_in_recovery() {
    // A zero-area /MediaBox, a zero-area /CropBox and a /CropBox outside
    // the media box: recovery mode falls back to the media box or US
    // Letter and records each decision; strict mode does not.
    for (boxes, expect, strict_renders) in [
        ("/MediaBox [0 0 0 0]", (612, 792), false),
        (
            "/MediaBox [0 0 300 200] /CropBox [0 0 0 0]",
            (300, 200),
            false,
        ),
        // Strict mode draws the crop box as written (a 100 × 100 page
        // showing nothing of the media box); recovery falls back.
        (
            "/MediaBox [0 0 300 200] /CropBox [400 400 500 500]",
            (300, 200),
            true,
        ),
    ] {
        let pdf = build_pdf(&[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                format!("<< /Type /Page /Parent 2 0 R {boxes} /Contents 4 0 R >>").into_bytes(),
            ),
            (4, stream_obj("", b"0 0 1 rg 0 0 50 50 re f")),
        ]);
        let strict = Document::from_bytes(&pdf).unwrap();
        assert_eq!(render(&strict).is_ok(), strict_renders, "{boxes}");
        let rec = Document::from_bytes_recovering(&pdf).unwrap();
        let r = render(&rec).unwrap();
        assert_eq!((r.width(), r.height()), expect, "{boxes}");
        assert_eq!(
            recovery_rules(&rec),
            vec![RecoveryRule::MediaBoxDefault],
            "{boxes}"
        );
    }
}

#[test]
fn page_tree_template_leaf_is_a_page_only_in_recovery() {
    // The second leaf says /Type /Template (Table 30 requires /Page;
    // ISO 32000-2 Table 31 gives /Template to page objects kept outside
    // the page tree).
    // Poppler, MuPDF and pdf.js count it as a page and draw it with its
    // own and its inherited attributes; strict mode refuses the tree.
    let two_with = |leaf_type: &str, rest: &str| {
        build_pdf(&[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 250 120] >>".to_vec(),
            ),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 5 0 R >>".to_vec(),
            ),
            (
                4,
                format!("<< /Type /{leaf_type} {rest} /Contents 6 0 R >>").into_bytes(),
            ),
            (5, stream_obj("", b"1 0 0 rg 0 0 100 100 re f")),
            (6, stream_obj("", b"0 0 1 rg 100 50 20 20 re f")),
            (
                7,
                b"<< /Type /Page /Parent 4 0 R /Contents 5 0 R >>".to_vec(),
            ),
        ])
    };
    let two = |leaf_type: &str, kids: &str| two_with(leaf_type, &format!("/Parent 2 0 R {kids}"));
    let pdf = two("Template", "");
    let e = Document::from_bytes(&pdf).unwrap_err();
    assert!(
        matches!(e, Error::Structure(ref m) if m.contains("unexpected /Type /Template")),
        "{e:?}"
    );
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    assert_eq!(rec.page_count(), 2);
    assert_eq!(recovery_rules(&rec), vec![RecoveryRule::TemplateReadAsPage]);
    // The page inherits its parent's /MediaBox, and draws its content.
    let mb = rec.pages()[1].media_box();
    assert_eq!((mb.urx, mb.ury), (250.0, 120.0));
    let r = render_page(&rec, &rec.pages()[1], &RenderOptions::default()).unwrap();
    assert_eq!((r.width(), r.height()), (250, 120));
    assert_eq!(px(&r, 110, 60), (0, 0, 255));
    assert_eq!(px(&r, 50, 60), (255, 255, 255));
    // The first page is as in a conforming file.
    assert_eq!(px(&render(&rec).unwrap(), 50, 50), (255, 0, 0));
    // A rewrite writes the leaf as what it was read as, /Type /Page: the
    // output opens strictly and draws the same.
    let out = kasane_pdf::rewrite(&rec).unwrap();
    let re = Document::from_bytes(&out).unwrap();
    assert_eq!(re.page_count(), 2);
    let r2 = render_page(&re, &re.pages()[1], &RenderOptions::default()).unwrap();
    assert_eq!((r2.width(), r2.height()), (250, 120));
    assert_eq!(px(&r2, 110, 60), (0, 0, 255));
    assert!(re.take_warnings().is_empty());

    // With /Kids the readers differ (MuPDF draws nothing of the kid);
    // without a /Parent naming the node that lists it, MuPDF and pdf.js
    // do not inherit the parent's attributes and Poppler does: an error
    // in both modes.
    // A kid written directly in /Kids (Table 29 requires indirect
    // references) has no object a writer could write as a page: an
    // error too.
    let direct = build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            b"<< /Type /Pages /Count 2 /MediaBox [0 0 250 120] /Kids [3 0 R \
              << /Type /Template /Parent 2 0 R /Contents 6 0 R >>] >>"
                .to_vec(),
        ),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 5 0 R >>".to_vec(),
        ),
        (5, stream_obj("", b"1 0 0 rg 0 0 100 100 re f")),
        (6, stream_obj("", b"0 0 1 rg 100 50 20 20 re f")),
    ]);
    for pdf in [
        two("Template", "/Kids [7 0 R] /Count 1"),
        two_with("Template", ""),
        two_with("Template", "/Parent 3 0 R"),
        direct,
    ] {
        for d in [
            Document::from_bytes(&pdf),
            Document::from_bytes_recovering(&pdf),
        ] {
            let e = d.unwrap_err();
            assert!(
                matches!(e, Error::Structure(ref m) if m.contains("unexpected /Type /Template")),
                "{e:?}"
            );
        }
    }
}

/// A two-page tree: page 3 (`/Type /Page`) and object 4 (`/Type
/// /{leaf_type}`, with `rest`), listed in `kids` order under the root 2.
fn tree_with_leaf(kids: &str, leaf_type: &str, rest: &str, extra: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            format!("<< /Type /Pages /Kids [{kids}] /Count 2 /MediaBox [0 0 250 120] >>")
                .into_bytes(),
        ),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 5 0 R >>".to_vec(),
        ),
        (
            4,
            format!("<< /Type /{leaf_type} {rest} /Contents 6 0 R >>").into_bytes(),
        ),
        (5, stream_obj("", b"1 0 0 rg 0 0 100 100 re f")),
        (6, stream_obj("", b"0 0 1 rg 100 50 20 20 re f")),
    ];
    objs.extend(extra.iter().cloned());
    build_pdf(&objs)
}

fn page_dict(doc: &Document, i: usize) -> kasane_pdf::Dict {
    let r = doc.pages()[i].object_ref().unwrap();
    doc.resolve(r).unwrap().as_dict().unwrap().clone()
}

#[test]
fn page_tree_template_leaf_inherits_and_is_written_as_a_page() {
    // Inherited /Rotate: the readers draw the leaf rotated (120 × 250).
    let pdf = build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 250 120] /Rotate 90 >>"
                .to_vec(),
        ),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 5 0 R >>".to_vec(),
        ),
        (
            4,
            b"<< /Type /Template /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
        ),
        (5, stream_obj("", b"1 0 0 rg 0 0 100 100 re f")),
        (6, stream_obj("", b"0 0 1 rg 100 50 20 20 re f")),
    ]);
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    assert_eq!(rec.pages()[1].rotate(), 90);
    let r = render_page(&rec, &rec.pages()[1], &RenderOptions::default()).unwrap();
    assert_eq!((r.width(), r.height()), (120, 250));

    // An edit of the recovered page is kept, and the page is written as
    // /Type /Page.
    let pdf = tree_with_leaf("3 0 R 4 0 R", "Template", "/Parent 2 0 R", &[]);
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let mut e = rec.edit().unwrap();
    let rect = kasane_pdf::Rect {
        llx: 10.0,
        lly: 10.0,
        urx: 60.0,
        ury: 60.0,
    };
    e.add_square(1, rect, [1.0, 0.0, 0.0], 2.0).unwrap();
    let out = e.rewrite().unwrap();
    let re = Document::from_bytes(&out).unwrap();
    let d = page_dict(&re, 1);
    assert_eq!(
        d.get(b"Type".as_slice()).and_then(|t| t.as_name()),
        Some(&b"Page"[..])
    );
    let annots = re.deref(d.get(b"Annots".as_slice()).unwrap()).unwrap();
    assert_eq!(annots.as_array().unwrap().len(), 1);

    // An input reference to an undefined object in the leaf stays the
    // null object (§7.3.10) when another page is edited: it is never
    // taken for an object the edit created.
    let pdf = tree_with_leaf(
        "4 0 R 3 0 R",
        "Template",
        "/Parent 2 0 R /Annots [4294967294 0 R]",
        &[],
    );
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let mut e = rec.edit().unwrap();
    e.add_square(1, rect, [1.0, 0.0, 0.0], 2.0).unwrap();
    let out = e.rewrite().unwrap();
    let re = Document::from_bytes(&out).unwrap();
    let d = page_dict(&re, 0);
    assert_eq!(
        d.get(b"Type".as_slice()).and_then(|t| t.as_name()),
        Some(&b"Page"[..])
    );
    let annots = re.deref(d.get(b"Annots".as_slice()).unwrap()).unwrap();
    let annots = annots.as_array().unwrap();
    assert_eq!(annots.len(), 1);
    assert!(
        matches!(re.deref(&annots[0]).unwrap(), kasane_pdf::Object::Null),
        "{annots:?}"
    );
}

#[test]
fn page_tree_leaves_the_readers_read_differently_stay_errors() {
    // The catalog listed as a leaf: written as a page, the file would
    // have no catalog. A middle node without /Parent above a /Template
    // leaf: MuPDF and pdf.js do not inherit through it, Poppler does.
    let catalog = build_pdf(&[
        (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /Parent 2 0 R /MediaBox [0 0 50 50] >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Pages /Kids [3 0 R 1 0 R] /Count 2 /MediaBox [0 0 250 120] >>".to_vec(),
        ),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 5 0 R >>".to_vec(),
        ),
        (5, stream_obj("", b"1 0 0 rg 0 0 100 100 re f")),
    ]);
    let middle = build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            b"<< /Type /Pages /Kids [3 0 R 8 0 R] /Count 2 /MediaBox [0 0 250 120] /Rotate 90 >>"
                .to_vec(),
        ),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 5 0 R >>".to_vec(),
        ),
        (
            4,
            b"<< /Type /Template /Parent 8 0 R /Contents 5 0 R >>".to_vec(),
        ),
        (5, stream_obj("", b"1 0 0 rg 0 0 100 100 re f")),
        (8, b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_vec()),
    ]);
    // Any other type names an object with another role: an optional
    // content group or membership dictionary listed as a leaf, read as a
    // page and written as one, would no longer hide what it hides.
    let ocg = tree_with_leaf("3 0 R 4 0 R", "OCG", "/Name (L) /Parent 2 0 R", &[]);
    let ocmd = tree_with_leaf(
        "3 0 R 4 0 R",
        "OCMD",
        "/OCGs [7 0 R] /P /AllOff /Parent 2 0 R",
        &[(7, b"<< /Type /OCG /Name (M) >>".to_vec())],
    );
    let other = tree_with_leaf("3 0 R 4 0 R", "Foo", "/Parent 2 0 R", &[]);
    // A /Template leaf the trailer also names (as /Info): not a page
    // only, so not written as one.
    let info = {
        let pdf = tree_with_leaf("3 0 R 4 0 R", "Template", "/Parent 2 0 R", &[]);
        let t = pdf
            .windows(13)
            .rposition(|w| w == b" /Root 1 0 R ")
            .unwrap();
        let mut out = pdf[..t].to_vec();
        out.extend_from_slice(b" /Root 1 0 R /Info 4 0 R ");
        // startxref is unchanged: the trailer comes after the table.
        out.extend_from_slice(&pdf[t + 13..]);
        out
    };
    for (pdf, ty) in [
        (catalog, "Catalog"),
        (middle, "Template"),
        (ocg, "OCG"),
        (ocmd, "OCMD"),
        (other, "Foo"),
        (info, "Template"),
    ] {
        for d in [
            Document::from_bytes(&pdf),
            Document::from_bytes_recovering(&pdf),
        ] {
            let e = d.unwrap_err();
            assert!(
                matches!(e, Error::Structure(ref m) if m.contains(&format!("unexpected /Type /{ty}"))),
                "{e:?}"
            );
        }
    }
}

/// A page drawing `content` with Helvetica as /F1.
fn text_page(content: &[u8]) -> Vec<u8> {
    build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
              /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", content)),
        (
            5,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ),
    ])
}

fn nested_bt(rules: &[RecoveryRule]) -> usize {
    rules
        .iter()
        .filter(|r| matches!(r, RecoveryRule::NestedBeginTextResetsMatrices))
        .count()
}

#[test]
fn nested_begin_text_resets_the_matrices_only_in_recovery() {
    // The second BT comes before the first text object's ET. Poppler,
    // MuPDF and pdf.js place "B" at 60 70 (the matrices reset), as
    // after an ET; strict mode refuses the stream.
    let nested = text_page(b"BT /F1 10 Tf 10 20 Td (A) Tj BT 60 70 Td (B) Tj ET");
    let strict = Document::from_bytes(&nested).unwrap();
    let e = strict.page_operations(&strict.pages()[0]).unwrap_err();
    assert!(e.to_string().contains("nested BT without ET"), "{e}");
    assert!(render(&strict).is_err());

    let rec = Document::from_bytes_recovering(&nested).unwrap();
    let t = extract_text(&rec, &rec.pages()[0], &TextOptions::default()).unwrap();
    let at: Vec<(Option<String>, (f64, f64))> = t
        .chars
        .iter()
        .map(|c| (c.unicode.clone(), c.origin))
        .collect();
    assert_eq!(
        at,
        vec![
            (Some("A".into()), (10.0, 20.0)),
            (Some("B".into()), (60.0, 70.0))
        ]
    );
    render(&rec).unwrap();
    assert_eq!(
        nested_bt(&recovery_rules(&rec)),
        2,
        "extraction and render each record it"
    );

    // A conforming file is read the same in both modes, with no rule.
    let ok = text_page(b"BT /F1 10 Tf 10 20 Td (A) Tj ET BT 60 70 Td (B) Tj ET");
    let d = Document::from_bytes_recovering(&ok).unwrap();
    render(&d).unwrap();
    assert_eq!(nested_bt(&recovery_rules(&d)), 0);
}

#[test]
fn a_nested_begin_text_keeps_one_text_clip() {
    // Tr 7 glyphs before and after the nested BT build one clip, as
    // Poppler and MuPDF draw it: the fill shows inside both glyphs. Two
    // separate text objects would intersect their clips (nothing shown).
    let glyph = |r: &RenderedPage, x: u32, y: u32| px(r, x, y) == (0, 0, 255);
    let nested = text_page(
        b"BT /F1 60 Tf 7 Tr 5 10 Td (I) Tj BT 50 10 Td (I) Tj ET 0 0 1 rg 0 0 100 100 re f",
    );
    let rec = Document::from_bytes_recovering(&nested).unwrap();
    let r = render(&rec).unwrap();
    let left = (0..r.width() / 2).any(|x| (0..r.height()).any(|y| glyph(&r, x, y)));
    let right = (r.width() / 2..r.width()).any(|x| (0..r.height()).any(|y| glyph(&r, x, y)));
    assert!(left && right, "both glyphs clip: left {left} right {right}");
    // Above the glyphs the clip hides the fill.
    assert_eq!(px(&r, r.width() / 2, 0), (255, 255, 255));
}

#[test]
fn a_show_without_a_font_shows_nothing_only_in_recovery() {
    // `Tj` and `TJ` before any `Tf`: Poppler, MuPDF and pdf.js show
    // nothing and do not move the text position (nor apply the TJ
    // numbers). The `X` shown after `Tf` starts where `Td` put it.
    let content = b"BT 10 20 Td (AB) Tj [(CD) -5000 (EF)] TJ /F1 10 Tf (X) Tj ET";
    let pdf = build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
              /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", content)),
        (
            5,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        ),
    ]);
    let strict = Document::from_bytes(&pdf).unwrap();
    let e = extract_text(&strict, &strict.pages()[0], &TextOptions::default()).unwrap_err();
    assert!(e.to_string().contains("no font selected"), "{e}");
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let t = extract_text(&rec, &rec.pages()[0], &TextOptions::default()).unwrap();
    let text: String = t
        .chars
        .iter()
        .filter_map(|c| c.unicode.as_deref())
        .collect();
    assert_eq!(text, "X");
    assert_eq!(t.chars[0].origin, (10.0, 20.0));
    assert_eq!(
        recovery_rules(&rec),
        vec![
            RecoveryRule::IgnoredShowWithoutFont,
            RecoveryRule::IgnoredShowWithoutFont
        ]
    );
    // `'` and `"` without a font stay errors: readers disagree on
    // whether the line still moves.
    for op in ["(AB) '", "1 2 (AB) \""] {
        let pdf = page(format!("BT {op} ET").as_bytes(), "", &[]);
        let rec = Document::from_bytes_recovering(&pdf).unwrap();
        let e = render(&rec).unwrap_err();
        assert!(e.to_string().contains("no font selected"), "{op}: {e}");
    }
}

fn zlib(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(data).unwrap();
    z.finish().unwrap()
}

/// `zlib(data)` with its Adler-32 checksum changed.
fn bad_checksum(data: &[u8]) -> Vec<u8> {
    let mut z = zlib(data);
    let n = z.len();
    z[n - 1] ^= 0xFF;
    z
}

#[test]
fn a_flate_checksum_is_recovered_for_content_and_images() {
    let blue = b"0 0 1 rg 0 0 100 100 re f";
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("wrong", bad_checksum(blue)),
        ("missing", {
            let z = zlib(blue);
            z[..z.len() - 4].to_vec()
        }),
        // A /Length that counts the end-of-line: bytes after the
        // checksum are not read, as after a correct one.
        ("wrong, then an end-of-line", {
            let mut z = bad_checksum(blue);
            z.extend_from_slice(b"\r\n\r\n\n");
            z
        }),
    ];
    for (name, data) in cases {
        let pdf = build_pdf(&[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> \
                  /Contents 4 0 R >>"
                    .to_vec(),
            ),
            (4, stream_obj("/Filter /FlateDecode", &data)),
        ]);
        let strict = Document::from_bytes(&pdf).unwrap();
        assert!(render(&strict).is_err(), "{name}");
        let rec = Document::from_bytes_recovering(&pdf).unwrap();
        let r = render(&rec).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(px(&r, 50, 50), (0, 0, 255), "{name}");
        assert_eq!(
            recovery_rules(&rec),
            vec![RecoveryRule::FlateChecksumIgnored],
            "{name}"
        );
    }
    // Image data, with a PNG predictor: a 2 × 1 RGB image, red then blue.
    // PNG filter type 0 (None) on the one row.
    let rows = [0u8, 255, 0, 0, 0, 0, 255];
    let pdf = build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
              /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", b"q 100 0 0 100 0 0 cm /Im Do Q")),
        (
            5,
            stream_obj(
                "/Type /XObject /Subtype /Image /Width 2 /Height 1 /ColorSpace /DeviceRGB \
                 /BitsPerComponent 8 /Filter /FlateDecode \
                 /DecodeParms << /Predictor 15 /Colors 3 /Columns 2 >>",
                &bad_checksum(&rows),
            ),
        ),
    ]);
    let strict = Document::from_bytes(&pdf).unwrap();
    assert!(render(&strict).is_err());
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let r = render(&rec).unwrap();
    assert_eq!(px(&r, 25, 50), (255, 0, 0));
    assert_eq!(px(&r, 75, 50), (0, 0, 255));
    assert_eq!(
        recovery_rules(&rec),
        vec![RecoveryRule::FlateChecksumIgnored]
    );
}

#[test]
fn flate_data_that_is_not_a_complete_zlib_stream_stays_an_error() {
    let blue = b"0 0 1 rg 0 0 100 100 re f";
    let mut fdict = bad_checksum(blue);
    // FLG with FDICT set (and the header check kept): a preset
    // dictionary no reader has.
    fdict[1] = 0xBB;
    assert_eq!((u16::from(fdict[0]) << 8 | u16::from(fdict[1])) % 31, 0);
    let mut cinfo = bad_checksum(blue);
    cinfo[0] = 0x88; // a 64 KiB window: not a zlib header
    let truncated = {
        let z = zlib(&blue.repeat(50));
        z[..z.len() / 2].to_vec()
    };
    for (name, data) in [
        ("FDICT", fdict),
        ("CINFO 8", cinfo),
        ("truncated", truncated),
    ] {
        let pdf = build_pdf(&[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> \
                  /Contents 4 0 R >>"
                    .to_vec(),
            ),
            (4, stream_obj("/Filter /FlateDecode", &data)),
        ]);
        let rec = Document::from_bytes_recovering(&pdf).unwrap();
        let e = render(&rec).unwrap_err();
        assert!(e.to_string().contains("FlateDecode failed"), "{name}: {e}");
    }
}

#[test]
fn a_show_without_a_font_adds_no_clip() {
    // `7 Tr` (clip only): the glyphs shown without a font add nothing
    // to the clip, so the fill after `ET` covers the page, as in
    // Poppler and MuPDF.
    let pdf = page(
        b"BT 7 Tr 10 50 Td (AB) Tj ET 0 0 1 rg 0 0 100 100 re f",
        "",
        &[],
    );
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    let r = render(&rec).unwrap();
    assert_eq!(px(&r, 90, 90), (0, 0, 255));
    assert_eq!(px(&r, 5, 5), (0, 0, 255));
    assert_eq!(
        recovery_rules(&rec),
        vec![RecoveryRule::IgnoredShowWithoutFont]
    );
}

/// An object number and its definition.
type Obj = (u32, Vec<u8>);

#[test]
fn an_acroform_that_is_not_a_dictionary_is_read_as_absent_only_in_recovery() {
    // A widget with a red /AP, a value and a /DA: drawn from its /AP, as
    // with no /AcroForm (Poppler, MuPDF and pdf.js draw these files as
    // the file without one).
    let with = |acroform: &str, extra: &[Obj]| {
        let mut objs = vec![
            (
                1,
                format!("<< /Type /Catalog /Pages 2 0 R {acroform} >>").into_bytes(),
            ),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> \
                  /Contents 4 0 R /Annots [5 0 R] >>"
                    .to_vec(),
            ),
            (4, stream_obj("", b"0 0 1 rg 0 0 20 20 re f")),
            (
                5,
                b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (f) /V (XYZ) \
                  /DA (/Helv 12 Tf 0 1 0 rg) /Rect [50 50 90 90] /AP << /N 6 0 R >> >>"
                    .to_vec(),
            ),
            (
                6,
                stream_obj(
                    "/Type /XObject /Subtype /Form /BBox [0 0 40 40]",
                    b"1 0 0 rg 0 0 40 40 re f",
                ),
            ),
        ];
        objs.extend(extra.iter().cloned());
        build_pdf(&objs)
    };
    let absent = Document::from_bytes(&with("", &[])).unwrap();
    let want = render(&absent).unwrap();
    assert_eq!(px(&want, 70, 30), (255, 0, 0));
    let cases: [(&str, &str, &[Obj]); 7] = [
        ("a stream", "/AcroForm 7 0 R", &[(7, stream_obj("", b"x"))]),
        ("an integer", "/AcroForm 5", &[]),
        ("a name", "/AcroForm /Foo", &[]),
        ("an array", "/AcroForm [5 0 R]", &[]),
        (
            "a reference to an integer",
            "/AcroForm 7 0 R",
            &[(7, b"42".to_vec())],
        ),
        (
            "a reference to null",
            "/AcroForm 7 0 R",
            &[(7, b"null".to_vec())],
        ),
        ("an undefined reference", "/AcroForm 99 0 R", &[]),
    ];
    for (name, acroform, extra) in cases {
        let pdf = with(acroform, extra);
        let strict = Document::from_bytes(&pdf).unwrap();
        let e = render(&strict).unwrap_err();
        assert!(
            e.to_string().contains("/AcroForm is not a dictionary"),
            "{name}: {e}"
        );
        let rec = Document::from_bytes_recovering(&pdf).unwrap();
        let r = render(&rec).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(r.pixels(), want.pixels(), "{name}");
        assert!(
            recovery_rules(&rec).contains(&RecoveryRule::IgnoredInvalidAcroForm),
            "{name}"
        );
        assert!(
            extract_text(
                &rec,
                &rec.pages()[0],
                &TextOptions::default().with_annotations(true)
            )
            .is_ok(),
            "{name}"
        );
        assert!(
            extract_text(
                &strict,
                &strict.pages()[0],
                &TextOptions::default().with_annotations(true)
            )
            .is_err(),
            "{name}"
        );
    }
    // A form dictionary is read as before: with /NeedAppearances the
    // value is drawn instead of the /AP.
    let rec = Document::from_bytes_recovering(&with(
        "/AcroForm << /Fields [5 0 R] /NeedAppearances true >>",
        &[],
    ))
    .unwrap();
    assert_ne!(px(&render(&rec).unwrap(), 70, 30), (255, 0, 0));
    assert!(!recovery_rules(&rec).contains(&RecoveryRule::IgnoredInvalidAcroForm));
}

#[test]
fn an_ignored_acroform_is_recorded_once_and_does_not_mark_annotations() {
    // Two pages, each with a FreeText without /AP (its text drawn with
    // the form's defaults, here those of no form) and a widget with an
    // /AP.
    let pg = |n: u32, annot: u32| {
        (
            n,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> \
                 /Contents 4 0 R /Annots [{annot} 0 R 7 0 R] >>"
            )
            .into_bytes(),
        )
    };
    let free = |n: u32| {
        (
            n,
            b"<< /Type /Annot /Subtype /FreeText /Rect [10 10 90 40] /DA (/Helv 9 Tf 0 g) \
              /Contents (Note) >>"
                .to_vec(),
        )
    };
    let pdf = build_pdf(&[
        (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /AcroForm [7 0 R] >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".to_vec(),
        ),
        pg(3, 6),
        (4, stream_obj("", b"")),
        pg(5, 9),
        free(6),
        (
            7,
            b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (f) /Rect [50 50 90 90] \
              /AP << /N 8 0 R >> >>"
                .to_vec(),
        ),
        (
            8,
            stream_obj(
                "/Type /XObject /Subtype /Form /BBox [0 0 40 40]",
                b"1 0 0 rg 0 0 40 40 re f",
            ),
        ),
        free(9),
    ]);
    let rec = Document::from_bytes_recovering(&pdf).unwrap();
    for p in rec.pages() {
        render_page(&rec, p, &RenderOptions::default()).unwrap();
        let t = extract_text(&rec, p, &TextOptions::default().with_annotations(true)).unwrap();
        assert!(!t.annotations.is_empty());
        assert!(
            t.annotations.iter().all(|a| !a.recovered),
            "{:?}",
            t.annotations
        );
    }
    assert_eq!(
        recovery_rules(&rec),
        vec![RecoveryRule::IgnoredInvalidAcroForm]
    );
}

#[test]
fn appearance_states_with_off_and_no_as() {
    // States: /Off red, any other green. Strict mode refuses them all
    // (the readers differ); recovery draws a button's /Off and nothing
    // for any other annotation, as two of the three readers do.
    let red = stream_obj(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        b"1 0 0 rg 0 0 10 10 re f",
    );
    let green = stream_obj(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        b"0 1 0 rg 0 0 10 10 re f",
    );
    let with = |catalog: &str, annot: &str, more: &[(u32, Vec<u8>)]| {
        let mut objs = vec![
            (
                1,
                format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>").into_bytes(),
            ),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> \
                  /Contents 4 0 R /Annots [5 0 R] >>"
                    .to_vec(),
            ),
            (4, stream_obj("", b"")),
            (
                5,
                format!(
                    "<< /Type /Annot {annot} /Rect [0 0 100 100] /AP << /N << {} >> >> >>",
                    if annot.contains("/FT /Btn") || annot.contains("/Parent") {
                        "/Off 6 0 R /Yes 7 0 R"
                    } else {
                        "/Off 6 0 R /A 7 0 R"
                    }
                )
                .into_bytes(),
            ),
            (6, red.clone()),
            (7, green.clone()),
        ];
        objs.extend(more.iter().cloned());
        build_pdf(&objs)
    };
    let radio_parent = [(8, b"<< /FT /Btn /Ff 49152 /T (r) /Kids [5 0 R] >>".to_vec())];
    let cases = [
        (
            "check box",
            with("", "/Subtype /Widget /FT /Btn /T (c)", &[]),
            (255, 0, 0),
        ),
        (
            "radio kid",
            with("", "/Subtype /Widget /Parent 8 0 R", &radio_parent),
            (255, 0, 0),
        ),
        ("square", with("", "/Subtype /Square", &[]), (255, 255, 255)),
        (
            "text field",
            with("", "/Subtype /Widget /FT /Tx /T (t)", &[]),
            (255, 255, 255),
        ),
        (
            "check box under /NeedAppearances",
            with(
                "/AcroForm << /Fields [5 0 R] /NeedAppearances true >>",
                "/Subtype /Widget /FT /Btn /T (c)",
                &[],
            ),
            (255, 255, 255),
        ),
        (
            "push button",
            with("", "/Subtype /Widget /FT /Btn /Ff 65536 /T (p)", &[]),
            (255, 255, 255),
        ),
        (
            "choice field",
            with("", "/Subtype /Widget /FT /Ch /T (c)", &[]),
            (255, 255, 255),
        ),
        (
            "widget without /FT",
            with("", "/Subtype /Widget /T (w)", &[]),
            (255, 255, 255),
        ),
        (
            "check box under /NeedAppearances by reference",
            with(
                "/AcroForm << /Fields [5 0 R] /NeedAppearances 9 0 R >>",
                "/Subtype /Widget /FT /Btn /T (c)",
                &[(9, b"true".to_vec())],
            ),
            (255, 255, 255),
        ),
        (
            "check box whose /V names no state",
            with("", "/Subtype /Widget /FT /Btn /T (c) /V /Zzz", &[]),
            (255, 0, 0),
        ),
    ];
    for (name, pdf, want) in cases {
        let strict = Document::from_bytes(&pdf).unwrap();
        let strict_r = render(&strict);
        let rec = Document::from_bytes_recovering(&pdf).unwrap();
        let r = render(&rec).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(px(&r, 50, 50), want, "{name}");
        let rules = recovery_rules(&rec);
        if name.ends_with("names no state") {
            // Read through /V in both modes, as before: no rule.
            assert_eq!(px(&strict_r.unwrap(), 50, 50), want);
            assert!(rules.is_empty(), "{name}: {rules:?}");
        } else {
            assert!(
                strict_r
                    .unwrap_err()
                    .to_string()
                    .contains("appearance states without /AS"),
                "{name}"
            );
            assert_eq!(
                rules,
                vec![RecoveryRule::UnselectedAppearanceState],
                "{name}"
            );
        }
    }
    // Still refused in recovery: a /V that is not a name or string.
    for annot in [
        "/Subtype /Widget /FT /Ch /T (c) /V [(A)]",
        "/Subtype /Widget /FT /Btn /T (c) /V 1",
    ] {
        let rec = Document::from_bytes_recovering(&with("", annot, &[])).unwrap();
        assert!(render(&rec).is_err(), "{annot}");
    }
    // An /AS naming a state: no rule.
    let rec = Document::from_bytes_recovering(&with(
        "",
        "/Subtype /Widget /FT /Btn /T (c) /AS /Yes",
        &[],
    ))
    .unwrap();
    assert_eq!(px(&render(&rec).unwrap(), 50, 50), (0, 255, 0));
    assert!(recovery_rules(&rec).is_empty());
}

#[test]
fn shared_states_with_off_are_judged_once_in_recovery() {
    // 300 annotations sharing one /N: /Off, one other live state, and
    // 20 000 states referring to a null object. The rule reads the shared
    // states once, not once per annotation (which exhausted the reference
    // budget).
    let nulls: String = (0..20_000).map(|i| format!("/U{i} 7 0 R ")).collect();
    let refs: String = (0..300).map(|i| format!("{} 0 R ", 100 + i)).collect();
    let mut objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> \
                 /Contents 4 0 R /Annots [{refs}] >>"
            )
            .into_bytes(),
        ),
        (4, stream_obj("", b"")),
        (
            5,
            stream_obj(
                "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
                b"1 0 0 rg 0 0 10 10 re f",
            ),
        ),
        (
            6,
            format!("<< /Off 5 0 R {nulls}/Yes 5 0 R >>").into_bytes(),
        ),
        (7, b"null".to_vec()),
    ];
    objs.extend((0..300).map(|i| {
        (
            100 + i,
            b"<< /Type /Annot /Subtype /Square /Rect [0 0 100 100] /AP << /N 6 0 R >> >>".to_vec(),
        )
    }));
    let rec = Document::from_bytes_recovering(&build_pdf(&objs)).unwrap();
    let r = render(&rec).unwrap();
    assert_eq!(px(&r, 50, 50), (255, 255, 255));
    assert_eq!(
        recovery_rules(&rec)
            .iter()
            .filter(|r| **r == RecoveryRule::UnselectedAppearanceState)
            .count(),
        300
    );
}
