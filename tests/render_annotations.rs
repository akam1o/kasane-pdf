//! Annotation appearance streams (§12.5.5): `/Annots` → `/AP` → `/N`,
//! `/AS` state selection, `/Rect` fitting with `/BBox` + `/Matrix`,
//! painting order, flags, and the refusals for appearances we would
//! have to invent.

use kasane_pdf::{extract_text, render_page, Document, Error, Limits, RenderOptions, TextOptions};

/// Assemble a PDF from `(number, body)` pairs; object 1 is the catalog.
fn pdf_objs(objs: &[(u32, String)]) -> Vec<u8> {
    let mut parts: Vec<Vec<u8>> = vec![b"%PDF-1.4\n".to_vec()];
    let mut offs: Vec<(u32, usize)> = Vec::new();
    for (n, body) in objs {
        offs.push((*n, parts.iter().map(|p| p.len()).sum()));
        parts.push(format!("{n} 0 obj\n").into_bytes());
        parts.push(body.as_bytes().to_vec());
        parts.push(b"\nendobj\n".to_vec());
    }
    let size = objs.iter().map(|(n, _)| *n).max().unwrap() + 1;
    let xref: usize = parts.iter().map(|p| p.len()).sum();
    parts.push(format!("xref\n0 {size}\n0000000000 65535 f \n").into_bytes());
    for n in 1..size {
        if let Some((_, o)) = offs.iter().find(|(on, _)| *on == n) {
            parts.push(format!("{o:010} 00000 n \n").into_bytes());
        } else {
            parts.push(b"0000000000 00000 f \n".to_vec());
        }
    }
    parts.push(format!("trailer\n<< /Size {size} /Root 1 0 R >>\n").into_bytes());
    parts.push(format!("startxref\n{xref}\n%%EOF\n").into_bytes());
    parts.concat()
}

/// A 200×200 page whose content is `content`, with `/Annots` `annots`
/// (object refs) and extra objects.
fn page_pdf(content: &str, annots: &str, extra: &[(u32, String)]) -> Vec<u8> {
    let mut objs = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".to_string()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R \
                 /Resources << >> /Annots [{annots}] >>"
            ),
        ),
        (
            4,
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
        ),
    ];
    objs.extend(extra.iter().cloned());
    pdf_objs(&objs)
}

fn stream(dict: &str, body: &str) -> String {
    format!(
        "<< {dict} /Length {} >>\nstream\n{body}\nendstream",
        body.len()
    )
}

fn render(pdf: &[u8]) -> Result<kasane_pdf::RenderedPage, Error> {
    let doc = Document::from_bytes(pdf)?;
    render_page(&doc, &doc.pages()[0], &RenderOptions::default())
}

/// RGB at pixmap (x, y) — y grows downward; page y = 200 − y.
fn px(page: &kasane_pdf::RenderedPage, x: u32, y: u32) -> (u8, u8, u8) {
    let p = page.pixmap().pixel(x, y).unwrap();
    (p.red(), p.green(), p.blue())
}

const RED: (u8, u8, u8) = (255, 0, 0);
const GREEN: (u8, u8, u8) = (0, 255, 0);
const BLUE: (u8, u8, u8) = (0, 0, 255);
const WHITE: (u8, u8, u8) = (255, 255, 255);

fn square(rect: &str, ap: &str, extra: &str) -> String {
    format!("<< /Type /Annot /Subtype /Square /Rect [{rect}] {ap} {extra} >>")
}

#[test]
fn appearance_stream_is_fitted_to_rect() {
    // BBox 100×50 → Rect [50 50 150 100] (same size, scale 1).
    let extra = vec![
        (10, square("50 50 150 100", "/AP << /N 11 0 R >>", "")),
        (
            11,
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 100 50]",
                "1 0 0 rg 0 0 100 50 re f",
            ),
        ),
    ];
    let r = render(&page_pdf("", "10 0 R", &extra)).unwrap();
    assert_eq!(px(&r, 100, 125), RED, "inside the annotation rect");
    assert_eq!(px(&r, 25, 125), WHITE, "left of it");
    assert_eq!(px(&r, 100, 75), WHITE, "above it");
    assert_eq!(px(&r, 175, 125), WHITE, "right of it");
}

#[test]
fn bbox_is_scaled_to_rect_when_sizes_differ() {
    // BBox 10×10 fitted to a 100×50 Rect → anisotropic scale; a fill
    // of the lower-left quarter of the BBox covers the lower-left
    // quarter of the Rect.
    let extra = vec![
        (10, square("50 50 150 100", "/AP << /N 11 0 R >>", "")),
        (
            11,
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
                "0 0 1 rg 0 0 5 5 re f",
            ),
        ),
    ];
    let r = render(&page_pdf("", "10 0 R", &extra)).unwrap();
    assert_eq!(
        px(&r, 75, 140),
        BLUE,
        "lower-left quarter (page 50..100 × 50..75)"
    );
    assert_eq!(px(&r, 125, 140), WHITE, "lower-right quarter untouched");
    assert_eq!(px(&r, 75, 110), WHITE, "upper-left quarter untouched");
}

#[test]
fn matrix_is_applied_before_fitting() {
    // /Matrix rotates the 100×50 BBox by 90° → a 50×100 box, fitted to
    // a 50×100 Rect: the whole Rect is painted, nothing outside.
    let extra = vec![
        (10, square("50 50 100 150", "/AP << /N 11 0 R >>", "")),
        (
            11,
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 100 50] /Matrix [0 1 -1 0 0 0]",
                "0 1 0 rg 0 0 100 50 re f",
            ),
        ),
    ];
    let r = render(&page_pdf("", "10 0 R", &extra)).unwrap();
    assert_eq!(px(&r, 75, 100), GREEN);
    assert_eq!(px(&r, 75, 60), GREEN, "near the top of the rect");
    assert_eq!(px(&r, 125, 100), WHITE, "outside the rect");
    assert_eq!(px(&r, 75, 40), WHITE);
}

#[test]
fn annotations_paint_over_content_in_array_order() {
    // Content paints red; annot A paints green over it; annot B (later
    // in /Annots) paints blue over the overlap.
    let extra = vec![
        (10, square("40 40 120 120", "/AP << /N 11 0 R >>", "")),
        (
            11,
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 80 80]",
                "0 1 0 rg 0 0 80 80 re f",
            ),
        ),
        (12, square("80 80 160 160", "/AP << /N 13 0 R >>", "")),
        (
            13,
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 80 80]",
                "0 0 1 rg 0 0 80 80 re f",
            ),
        ),
    ];
    let r = render(&page_pdf(
        "1 0 0 rg 0 0 200 200 re f",
        "10 0 R 12 0 R",
        &extra,
    ))
    .unwrap();
    assert_eq!(px(&r, 60, 140), GREEN, "A over content");
    assert_eq!(px(&r, 100, 100), BLUE, "B over A in the overlap");
    assert_eq!(px(&r, 140, 60), BLUE);
    assert_eq!(px(&r, 20, 20), RED, "content elsewhere");
}

#[test]
fn as_selects_the_appearance_state() {
    let states = "/AP << /N << /On 11 0 R /Off 12 0 R >> >>";
    let on = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        "1 0 0 rg 0 0 10 10 re f",
    );
    let off = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        "0 1 0 rg 0 0 10 10 re f",
    );
    for (as_, expect) in [("/AS /On", RED), ("/AS /Off", GREEN)] {
        let extra = vec![
            (
                10,
                format!("<< /Type /Annot /Subtype /Widget /Rect [50 50 150 150] {states} {as_} >>"),
            ),
            (11, on.clone()),
            (12, off.clone()),
        ];
        let r = render(&page_pdf("", "10 0 R", &extra)).unwrap();
        assert_eq!(px(&r, 100, 100), expect, "{as_}");
    }
    // /AS naming a state with no stream → draws nothing, not an error.
    let extra = vec![
        (
            10,
            format!(
                "<< /Type /Annot /Subtype /Widget /Rect [50 50 150 150] {states} /AS /Maybe >>"
            ),
        ),
        (11, on.clone()),
        (12, off.clone()),
    ];
    let r = render(&page_pdf("", "10 0 R", &extra)).unwrap();
    assert_eq!(px(&r, 100, 100), WHITE);
    // Several states and no /AS → ambiguous → Unsupported.
    let extra = vec![
        (
            10,
            format!("<< /Type /Annot /Subtype /Widget /Rect [50 50 150 150] {states} >>"),
        ),
        (11, on.clone()),
        (12, off),
    ];
    match render(&page_pdf("", "10 0 R", &extra)) {
        Err(Error::Unsupported { feature, .. }) => assert!(feature.contains("/AS"), "{feature}"),
        other => panic!("expected Unsupported, got {other:?}"),
    }
    // A single state without /AS is unambiguous.
    let extra = vec![
        (10, "<< /Type /Annot /Subtype /Widget /Rect [50 50 150 150] /AP << /N << /Only 11 0 R >> >> >>".to_string()),
        (11, on),
    ];
    let r = render(&page_pdf("", "10 0 R", &extra)).unwrap();
    assert_eq!(px(&r, 100, 100), RED);
}

#[test]
fn hidden_noview_popup_and_bare_link_are_skipped() {
    let red = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        "1 0 0 rg 0 0 10 10 re f",
    );
    let extra = vec![
        (10, square("0 0 200 200", "/AP << /N 14 0 R >>", "/F 2")), // Hidden
        (11, square("0 0 200 200", "/AP << /N 14 0 R >>", "/F 32")), // NoView
        (
            12,
            "<< /Type /Annot /Subtype /Popup /Rect [0 0 200 200] /AP << /N 14 0 R >> /Open true >>"
                .to_string(),
        ),
        (
            13,
            "<< /Type /Annot /Subtype /Link /Rect [0 0 200 200] >>".to_string(),
        ),
        (14, red),
    ];
    let r = render(&page_pdf("", "10 0 R 11 0 R 12 0 R 13 0 R", &extra)).unwrap();
    assert_eq!(px(&r, 100, 100), WHITE, "none of them may paint");
    // The same Square *without* the flag does paint — the flag was
    // the reason, not a silent skip.
    let extra = vec![
        (10, square("0 0 200 200", "/AP << /N 14 0 R >>", "/F 4")), // Print only
        (
            14,
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
                "1 0 0 rg 0 0 10 10 re f",
            ),
        ),
    ];
    let r = render(&page_pdf("", "10 0 R", &extra)).unwrap();
    assert_eq!(px(&r, 100, 100), RED);
}

#[test]
fn annotation_without_appearance_is_unsupported() {
    // A /Stamp has no normative look without /AP (geometric markups
    // are synthesised — see render_annot_synthesis.rs).
    let extra = vec![(
        10,
        "<< /Type /Annot /Subtype /Stamp /Rect [50 50 150 150] /C [1 0 0] >>".to_string(),
    )];
    match render(&page_pdf("", "10 0 R", &extra)) {
        Err(Error::Unsupported { feature, detail }) => {
            assert!(feature.contains("without appearance"), "{feature}");
            assert!(detail.contains("/Stamp"), "{detail}");
        }
        other => panic!("expected Unsupported, got {other:?}"),
    }
    // Extraction is unaffected by the refusal — annotations are not
    // page text.
    let doc = Document::from_bytes(&page_pdf("", "10 0 R", &extra)).unwrap();
    assert!(extract_text(&doc, &doc.pages()[0], &TextOptions::default()).is_ok());
}

/// A `null` entry (a reference to a free object resolves to null,
/// §7.3.9/§7.3.10) is skipped; any other non-dictionary is malformed.
#[test]
fn null_annots_entries_are_skipped() {
    let extra = vec![
        (10, square("50 50 150 100", "/AP << /N 11 0 R >>", "")),
        (
            11,
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 100 50]",
                "1 0 0 rg 0 0 100 50 re f",
            ),
        ),
    ];
    let r = render(&page_pdf("", "null 10 0 R", &extra)).unwrap();
    assert_eq!(px(&r, 100, 125), RED);
    let err = render(&page_pdf("", "42 10 0 R", &extra)).unwrap_err();
    assert!(matches!(err, Error::Structure(_)), "{err:?}");
}

#[test]
fn malformed_rect_or_bbox_is_a_structure_error() {
    let ok_ap = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        "0 0 10 10 re f",
    );
    let extra = vec![
        (10, square("50 50 150", "/AP << /N 11 0 R >>", "")),
        (11, ok_ap),
    ];
    assert!(matches!(
        render(&page_pdf("", "10 0 R", &extra)),
        Err(Error::Structure(_))
    ));
    let no_bbox = stream("/Type /XObject /Subtype /Form", "0 0 10 10 re f");
    let extra = vec![
        (10, square("50 50 150 150", "/AP << /N 11 0 R >>", "")),
        (11, no_bbox),
    ];
    assert!(matches!(
        render(&page_pdf("", "10 0 R", &extra)),
        Err(Error::Structure(_))
    ));
    // Reversed Rect corners are legal (normalised), degenerate BBox
    // gets scale 1 rather than a division by zero.
    let flat = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 0]",
        "0 0 100 0 re f",
    );
    let extra = vec![
        (10, square("150 150 50 50", "/AP << /N 11 0 R >>", "")),
        (11, flat),
    ];
    assert!(render(&page_pdf("", "10 0 R", &extra)).is_ok());
}

#[test]
fn nested_form_inside_appearance_uses_its_own_resources() {
    let extra = vec![
        (10, square("50 50 150 150", "/AP << /N 11 0 R >>", "")),
        (
            11,
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 100 100] \
                 /Resources << /XObject << /Inner 12 0 R >> >>",
                "q 1 0 0 1 25 25 cm /Inner Do Q",
            ),
        ),
        (
            12,
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 50 50]",
                "0 0 1 rg 0 0 50 50 re f",
            ),
        ),
    ];
    let r = render(&page_pdf("", "10 0 R", &extra)).unwrap();
    assert_eq!(px(&r, 100, 100), BLUE, "inner form centred in the rect");
    assert_eq!(px(&r, 60, 140), WHITE, "outside the inner form");
}

#[test]
fn opaque_transparency_group_appearance_runs_inline() {
    // Acrobat writes /Group /S /Transparency on most appearance
    // streams; under opaque Normal state it paints identically inline.
    let grp = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group << /S /Transparency /CS /DeviceRGB /I true >>",
        "1 0 0 rg 0 0 10 10 re f",
    );
    let extra = vec![
        (10, square("50 50 150 150", "/AP << /N 11 0 R >>", "")),
        (11, grp),
    ];
    let r = render(&page_pdf("", "10 0 R", &extra)).unwrap();
    assert_eq!(px(&r, 100, 100), RED);
    // A knockout group composites each object against the group's
    // initial backdrop; a single opaque object paints the same.
    let ko = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group << /S /Transparency /K true >>",
        "1 0 0 rg 0 0 10 10 re f",
    );
    let extra = vec![
        (10, square("50 50 150 150", "/AP << /N 11 0 R >>", "")),
        (11, ko),
    ];
    assert!(matches!(
        render(&page_pdf("", "10 0 R", &extra)).map(|r| px(&r, 100, 100)),
        Ok(RED)
    ));
}

#[test]
fn annotation_state_does_not_leak_from_page_content() {
    // Page content leaves a non-identity CTM, a clip and a fill colour
    // behind (no Q); the appearance must start from a fresh state.
    let content = "2 0 0 2 100 100 cm 0 0 1 rg 0 0 10 10 re W n";
    let extra = vec![
        (10, square("20 20 60 60", "/AP << /N 11 0 R >>", "")),
        (
            11,
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
                "1 0 0 rg 0 0 10 10 re f",
            ),
        ),
    ];
    let r = render(&page_pdf(content, "10 0 R", &extra)).unwrap();
    assert_eq!(
        px(&r, 40, 160),
        RED,
        "drawn at its own Rect with its own colour"
    );
}

#[test]
fn page_without_annotations_is_unchanged() {
    let r = render(&page_pdf("0 0 1 rg 10 10 20 20 re f", "", &[])).unwrap();
    assert_eq!(px(&r, 20, 180), BLUE);
    assert!(r.font_substitutions().is_empty());
}

/// `/AP /N` states whose values are all `null` (directly or through an
/// undefined reference) are absent (§7.3.7, §7.3.10): no appearance, so
/// nothing is drawn — not "states without /AS". One non-null state among
/// null ones is unambiguous; two non-null states without `/AS` are still
/// refused.
#[test]
fn null_appearance_states_are_absent() {
    let annot = |n: &str| {
        format!("<< /Type /Annot /Subtype /Square /Rect [0 0 200 200] /AP << /N << {n} >> >> >>")
    };
    let red = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        "1 0 0 rg 0 0 10 10 re f",
    );
    for n in ["/Yes null /Off null", "/Yes 99 0 R /Off null"] {
        let extra = vec![(10, annot(n)), (14, red.clone())];
        let r = render(&page_pdf("", "10 0 R", &extra)).unwrap_or_else(|e| panic!("{n}: {e:?}"));
        assert_eq!(px(&r, 100, 100), WHITE, "{n}");
    }
    let extra = vec![(10, annot("/Yes 14 0 R /Off null")), (14, red.clone())];
    let r = render(&page_pdf("", "10 0 R", &extra)).unwrap();
    assert_eq!(px(&r, 100, 100), (255, 0, 0), "the one live state is drawn");
    let extra = vec![(10, annot("/Yes 14 0 R /Off 14 0 R")), (14, red)];
    assert!(matches!(
        render(&page_pdf("", "10 0 R", &extra)),
        Err(Error::Unsupported {
            feature: "annotation appearance states without /AS",
            ..
        })
    ));
}

/// Several `/AP /N` states, no `/AS`, none of them `/Off` (a null
/// `/Off` is absent): Poppler, MuPDF and pdf.js draw nothing for a
/// non-widget, or for a widget whose field has no `/V`. With an `/Off`
/// state they differ: still refused; a `/V` that is neither a name nor
/// a string: refused; a name `/V`: read through it, as before.
#[test]
fn appearance_states_without_as_or_off_draw_nothing() {
    let red = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        "1 0 0 rg 0 0 10 10 re f",
    );
    let states = "/A 14 0 R /B 14 0 R /C 14 0 R";
    let annot = |entries: &str, n: &str| {
        format!("<< /Type /Annot {entries} /Rect [0 0 200 200] /AP << /N << {n} >> >> >>")
    };
    for (entries, n) in [
        ("/Subtype /Square", states),
        ("/Subtype /Widget /FT /Tx /T (t)", states),
        (
            "/Subtype /Widget /FT /Tx /T (t) /DA (/Helv 0 Tf 0 g)",
            states,
        ),
        ("/Subtype /Widget /FT /Ch /T (c)", states),
        ("/Subtype /Widget /T (w)", states),
        ("/Subtype /Widget /FT /Btn /T (b)", states),
        ("/Subtype /Widget /FT /Btn /Ff 32768 /T (b)", states),
        (
            "/Subtype /Widget /FT /Tx /T (t)",
            "/A 14 0 R /B 14 0 R /Off null",
        ),
    ] {
        let extra = vec![(10, annot(entries, n)), (14, red.clone())];
        let r = render(&page_pdf("0 0 1 rg 0 0 20 20 re f", "10 0 R", &extra))
            .unwrap_or_else(|e| panic!("{entries}: {e:?}"));
        assert_eq!(px(&r, 100, 100), WHITE, "{entries}");
        assert_eq!(
            px(&r, 10, 190),
            BLUE,
            "{entries}: the page content is drawn"
        );
    }
    for (entries, n) in [
        ("/Subtype /Square", "/A 14 0 R /Off 14 0 R"),
        ("/Subtype /Widget /FT /Tx /T (t)", "/A 14 0 R /Off 14 0 R"),
        (
            "/Subtype /Widget /FT /Btn /T (b)",
            "/Off 14 0 R /Yes 14 0 R",
        ),
        ("/Subtype /Widget /FT /Ch /T (c) /V [(A)]", states),
    ] {
        let extra = vec![(10, annot(entries, n)), (14, red.clone())];
        assert!(
            matches!(
                render(&page_pdf("", "10 0 R", &extra)),
                Err(Error::Unsupported {
                    feature: "annotation appearance states without /AS",
                    ..
                })
            ),
            "{entries} {n}"
        );
    }
    // A value inherited from the parent field: read through it (kasane's
    // reading, kept as before; for a field that is not a button no
    // reader draws a state — docs/limitations.md).
    let green = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        "0 1 0 rg 0 0 10 10 re f",
    );
    let extra = vec![
        (
            10,
            annot("/Subtype /Widget /Parent 11 0 R", "/A 14 0 R /B 15 0 R"),
        ),
        (11, "<< /FT /Ch /T (c) /V /B /Kids [10 0 R] >>".to_string()),
        (14, red),
        (15, green),
    ];
    let r = render(&page_pdf("", "10 0 R", &extra)).unwrap();
    assert_eq!(px(&r, 100, 100), (0, 255, 0));
}

/// `/AS` given by reference is resolved as a name, as Poppler, MuPDF
/// and pdf.js read it; a reference to an undefined object or a string
/// selects no state. A chain of references is followed (as MuPDF;
/// Poppler and pdf.js resolve one level — docs/limitations.md).
#[test]
fn appearance_state_by_reference() {
    let fill = |rgb: &str| {
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
            &format!("{rgb} rg 0 0 10 10 re f"),
        )
    };
    let draw = |entries: &str, n: &str, extra_objs: &[(u32, &str)]| {
        let mut extra = vec![
            (
                10,
                format!("<< /Type /Annot {entries} /Rect [0 0 200 200] /AP << /N << {n} >> >> >>"),
            ),
            (14, fill("1 0 0")),
            (15, fill("0 1 0")),
        ];
        extra.extend(extra_objs.iter().map(|(i, o)| (*i, o.to_string())));
        render(&page_pdf("", "10 0 R", &extra)).map(|r| px(&r, 100, 100))
    };
    let green = (0, 255, 0);
    // A non-widget with an /Off state, and a check box whose /V says
    // otherwise: the referenced state is drawn.
    assert_eq!(
        draw(
            "/Subtype /Square /AS 20 0 R",
            "/A 15 0 R /Off 14 0 R",
            &[(20, "/A")]
        )
        .unwrap(),
        green
    );
    assert_eq!(
        draw(
            "/Subtype /Widget /FT /Btn /T (b) /V /Off /AS 20 0 R",
            "/Off 14 0 R /A 15 0 R",
            &[(20, "/A")]
        )
        .unwrap(),
        green
    );
    // An undefined object, a string: no state selected.
    for objs in [&[][..], &[(20, "(A)")][..]] {
        assert_eq!(
            draw("/Subtype /Square /AS 20 0 R", "/A 15 0 R /B 14 0 R", objs).unwrap(),
            WHITE,
            "{objs:?}"
        );
    }
    assert_eq!(
        draw(
            "/Subtype /Square /AS 20 0 R",
            "/A 15 0 R /B 14 0 R",
            &[(20, "21 0 R"), (21, "/A")]
        )
        .unwrap(),
        green
    );
    // A reference cycle selects no state; the page still renders.
    assert_eq!(
        draw(
            "/Subtype /Square /AS 20 0 R",
            "/A 15 0 R /B 14 0 R",
            &[(20, "20 0 R")]
        )
        .unwrap(),
        WHITE
    );
    assert_eq!(
        draw(
            "/Subtype /Square /AS 20 0 R",
            "/A 15 0 R /B 14 0 R",
            &[(20, "21 0 R"), (21, "20 0 R")]
        )
        .unwrap(),
        WHITE
    );
}

/// An annotation listed 2 000 times, and 2 000 annotations sharing one
/// /AP or one /N, of 20 000 states (no /AS, none /Off; the states given
/// by reference, or directly): the page reads each shared object once,
/// so it costs what one annotation costs.
#[test]
fn shared_appearance_states_are_read_once() {
    for value in ["14 0 R", "1"] {
        shared_states_case(value);
    }
}

fn shared_states_case(value: &str) {
    let states: String = (0..20_000).map(|i| format!("/S{i} {value} ")).collect();
    let red = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        "1 0 0 rg 0 0 10 10 re f",
    );
    let square =
        |ap: &str| format!("<< /Type /Annot /Subtype /Square /Rect [0 0 200 200] /AP {ap} >>");
    let listed = |ap: &str| ("10 0 R ".repeat(2_000), vec![(10, square(ap))]);
    let each = |ap: &dyn Fn(u32) -> String| {
        let refs: String = (0..2_000).map(|i| format!("{} 0 R ", 100 + i)).collect();
        let mut objs: Vec<(u32, String)> = (0..2_000).map(|i| (100 + i, square(&ap(i)))).collect();
        // One-hop chains to the shared /N, one per annotation.
        objs.extend((0..2_000).map(|i| (3_000 + i, "15 0 R".to_string())));
        (refs, objs)
    };
    let direct = format!("<< /N << {states}>> >>");
    let cases = [
        ("one annotation", listed("<< /N 15 0 R >>")),
        ("one annotation, direct /AP and /N", listed(&direct)),
        ("shared /AP", each(&|_| "16 0 R".to_string())),
        ("shared /N", each(&|_| "<< /N 15 0 R >>".to_string())),
        (
            "/N through a chain each",
            each(&|i| format!("<< /N {} 0 R >>", 3_000 + i)),
        ),
    ];
    for (name, (refs, annots)) in cases {
        let mut extra = vec![
            (14, red.clone()),
            (15, format!("<< {states}>>")),
            (16, "<< /N 15 0 R >>".to_string()),
        ];
        extra.extend(annots);
        let pdf = page_pdf("0 0 1 rg 0 0 20 20 re f", refs.trim_end(), &extra);
        let t = std::time::Instant::now();
        let r = render(&pdf).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(px(&r, 100, 100), WHITE, "{name}");
        assert!(t.elapsed().as_secs() < 20, "{name}: {:?}", t.elapsed());
    }
}

#[test]
fn annotations_read_again_are_charged_to_the_decoded_budget() {
    // Two hidden annotations, each about 38 MB once parsed (two arrays of
    // 600 000 numbers), listed in turn: together they exceed what the
    // page keeps of its annotations, so each use reads one again. That is
    // charged like a repeated decode and ends at the budget, not after
    // uses × size of work. One of them listed as often is read once.
    let numbers = "0 ".repeat(600_000);
    let big = |n: u32| {
        (
            n,
            format!(
                "<< /Type /Annot /Subtype /Square /F 2 /Rect [0 0 200 200] \
                 /A [{numbers}] /B [{numbers}] >>"
            ),
        )
    };
    let limits = Limits::default().with_max_total_decoded_bytes(256 << 20);
    let draw = |annots: String| {
        let pdf = page_pdf("", annots.trim_end(), &[big(10), big(11)]);
        let doc = Document::from_bytes_with_limits(&pdf, limits.clone()).unwrap();
        let t = std::time::Instant::now();
        let r = render_page(&doc, &doc.pages()[0], &RenderOptions::default());
        assert!(t.elapsed().as_secs() < 60, "{:?}", t.elapsed());
        r
    };
    if let Err(e) = draw("10 0 R ".repeat(200)) {
        panic!("{e:?}");
    }
    match draw("10 0 R 11 0 R ".repeat(100)) {
        Err(Error::LimitExceeded { limit, .. }) => assert_eq!(limit, "max_total_decoded_bytes"),
        other => panic!("{:?}", other.map(|_| ())),
    }
}

#[test]
fn an_appearance_too_large_to_keep_used_once_is_not_charged_again() {
    // A 65 MB appearance stream, more than the page keeps: drawn once,
    // it is charged once (the decoded budget below fits it once, not
    // twice).
    let mut body = "1 0 0 rg 0 0 10 10 re f\n".to_string();
    body.push_str(&" ".repeat(65 << 20));
    let pdf = page_pdf(
        "",
        "10 0 R",
        &[
            (
                10,
                "<< /Type /Annot /Subtype /Square /Rect [0 0 200 200] /AP << /N 11 0 R >> >>"
                    .to_string(),
            ),
            (
                11,
                stream("/Type /XObject /Subtype /Form /BBox [0 0 10 10]", &body),
            ),
        ],
    );
    let limits = Limits::default().with_max_total_decoded_bytes(100 << 20);
    let doc = Document::from_bytes_with_limits(&pdf, limits.clone()).unwrap();
    let r = render_page(&doc, &doc.pages()[0], &RenderOptions::default()).unwrap();
    assert_eq!(px(&r, 100, 100), RED);
}

#[test]
fn states_sharing_one_large_stream_read_it_once() {
    // 90 000 states of one /N, all the same 8 MB stream, no /AS: telling
    // which states are live reads the stream once, not once per state.
    let mut body = "1 0 0 rg 0 0 10 10 re f\n".to_string();
    body.push_str(&" ".repeat(8 << 20));
    let states: String = (0..90_000).map(|i| format!("/S{i} 11 0 R ")).collect();
    let pdf = page_pdf(
        "0 0 1 rg 0 0 20 20 re f",
        "10 0 R",
        &[
            (
                10,
                format!(
                    "<< /Type /Annot /Subtype /Square /Rect [0 0 200 200] /AP << /N << {states}>> >> >>"
                ),
            ),
            (
                11,
                stream("/Type /XObject /Subtype /Form /BBox [0 0 10 10]", &body),
            ),
        ],
    );
    let t = std::time::Instant::now();
    let r = render(&pdf).unwrap();
    assert_eq!(px(&r, 100, 100), WHITE);
    assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
}

#[test]
fn an_appearance_skipped_in_recovery_is_not_copied_at_each_use() {
    // Recovery mode: an appearance without /BBox is skipped. One
    // annotation listed 20 000 times, its 8 MB appearance /N itself or a
    // state selected by /AS: skipped without copying it at each use.
    let mut body = "1 0 0 rg 0 0 10 10 re f\n".to_string();
    body.push_str(&" ".repeat(8 << 20));
    for ap in ["<< /N 11 0 R >>", "<< /N << /On 11 0 R /Off 11 0 R >> >>"] {
        let pdf = page_pdf(
            "",
            "10 0 R ".repeat(20_000).trim_end(),
            &[
                (
                    10,
                    format!(
                        "<< /Type /Annot /Subtype /Square /Rect [0 0 200 200] /AS /On /AP {ap} >>"
                    ),
                ),
                (11, stream("/Type /XObject /Subtype /Form", &body)),
            ],
        );
        let doc = Document::from_bytes_recovering(&pdf).unwrap();
        let t = std::time::Instant::now();
        let r = render_page(&doc, &doc.pages()[0], &RenderOptions::default()).unwrap();
        assert_eq!(px(&r, 100, 100), WHITE, "{ap}");
        assert!(t.elapsed().as_secs() < 5, "{ap}: {:?}", t.elapsed());
    }
}
