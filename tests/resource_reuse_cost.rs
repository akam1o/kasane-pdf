//! A resource named at many operators — a shading (`sh`), marked-content
//! properties (`BDC`), a colour space (`cs`), a font through a large
//! resource dictionary (`Tf`) — is read once for the painting; an object
//! read again from the file within an operation is charged what reading
//! it costs (the bytes lexed, a stream's data aside) to
//! `max_total_decoded_bytes`, as a decode repeated is.

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{
    audit_residuals, extract_text, redact, render_page, Document, Error, Limits, RedactOptions,
    RenderOptions, TextOptions,
};

/// 4 MB of a string no reader uses: what each read of its object costs.
fn padding() -> String {
    format!("({})", "A".repeat(4 << 20))
}

/// 4 MB of white space: as much to read, nothing parsed.
fn blank_padding() -> String {
    " ".repeat(4 << 20)
}

/// A page whose content is `op` `uses` times; `res` the page resources,
/// object 5 the resource, `catalog_extra` added to the catalog.
fn page(op: &str, uses: usize, res: &str, obj5: Vec<u8>, catalog_extra: &str) -> Vec<u8> {
    build_pdf(&[
        (
            1,
            format!("<< /Type /Catalog /Pages 2 0 R {catalog_extra} >>").into_bytes(),
        ),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources {res} \
                 /Contents 4 0 R >>"
            )
            .into_bytes(),
        ),
        (4, stream_obj("", op.repeat(uses).as_bytes())),
        (5, obj5),
    ])
}

fn shading_page(uses: usize) -> Vec<u8> {
    page(
        "/S sh\n",
        uses,
        "<< /Shading << /S 5 0 R >> >>",
        format!(
            "<< /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 100 0] /Function \
             << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 1 >> /Pad {} >>",
            padding()
        )
        .into_bytes(),
        "",
    )
}

fn properties_page(uses: usize) -> Vec<u8> {
    page(
        "/OC /P BDC 0 0 10 10 re f BT /F 12 Tf 10 50 Td (a) Tj ET EMC\n",
        uses,
        "<< /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> \
         /Properties << /P 5 0 R >> >>",
        format!("<< /Type /OCG /Name (L) /Pad {} >>", padding()).into_bytes(),
        "/OCProperties << /OCGs [5 0 R] /D << >> >>",
    )
}

fn colour_space_page(uses: usize) -> Vec<u8> {
    page(
        "/C cs 0.5 sc 0 0 10 10 re f\n",
        uses,
        "<< /ColorSpace << /C [/ICCBased 5 0 R] >> >>",
        stream_obj(
            &format!("/N 1 /Alternate /DeviceGray /Pad {}", padding()),
            b"not a profile",
        ),
        "",
    )
}

/// The font category a padded indirect dictionary, `Tf` at every use.
fn font_category_page(uses: usize) -> Vec<u8> {
    page(
        "BT /F 12 Tf 10 50 Td (a) Tj ET\n",
        uses,
        "<< /Font 5 0 R >>",
        format!(
            "<< /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> {} >>",
            blank_padding()
        )
        .into_bytes(),
        "",
    )
}

/// A budget the padding read about eight times exceeds.
fn tight() -> Limits {
    Limits::default().with_max_total_decoded_bytes(32 << 20)
}

fn render(pdf: &[u8], limits: Limits) -> Result<(), Error> {
    let doc = Document::from_bytes_with_limits(pdf, limits.clone())?;
    render_page(
        &doc,
        &doc.pages()[0],
        &RenderOptions::default().with_limits(limits),
    )
    .map(|_| ())
}

fn text(pdf: &[u8], limits: Limits) -> Result<(), Error> {
    let doc = Document::from_bytes_with_limits(pdf, limits.clone())?;
    extract_text(
        &doc,
        &doc.pages()[0],
        &TextOptions::default().with_limits(limits),
    )
    .map(|_| ())
}

#[test]
fn a_resource_named_at_every_operator_is_read_once() {
    // Few resolutions allowed: 500 uses could not each read it again.
    let limits = tight().with_max_reference_depth(400);
    for (what, pdf) in [
        ("sh", shading_page(500)),
        ("BDC", properties_page(500)),
        ("cs", colour_space_page(500)),
        ("Tf", font_category_page(500)),
    ] {
        render(&pdf, limits.clone()).unwrap_or_else(|e| panic!("{what}: render: {e:?}"));
        text(&pdf, limits.clone()).unwrap_or_else(|e| panic!("{what}: text: {e:?}"));
    }
}

/// A form drawn many times starts its resources afresh at each draw:
/// its colour space is parsed again, and the profile stream read again
/// is charged, so the work stops at the budget — padded with a string
/// or with white space alike.
#[test]
fn an_object_read_again_is_charged() {
    for pad in [format!("/Pad {}", padding()), blank_padding()] {
        let form = stream_obj(
            "/Type /XObject /Subtype /Form /BBox [0 0 100 100] \
             /Resources << /ColorSpace << /C [/ICCBased 6 0 R] >> >>",
            b"/C cs 0.5 sc 0 0 10 10 re f",
        );
        let pdf = build_pdf(&[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
                  /Resources << /XObject << /X 5 0 R >> >> /Contents 4 0 R >>"
                    .to_vec(),
            ),
            (4, stream_obj("", "/X Do\n".repeat(50).as_bytes())),
            (5, form),
            (
                6,
                stream_obj(
                    &format!("/N 1 /Alternate /DeviceGray {pad}"),
                    b"not a profile",
                ),
            ),
        ]);
        let e = render(&pdf, tight()).unwrap_err();
        assert!(
            matches!(
                e,
                Error::LimitExceeded {
                    limit: "max_total_decoded_bytes",
                    ..
                }
            ),
            "{e:?}"
        );
        // Within the default budget it is drawn.
        render(&pdf, Limits::default()).unwrap();
    }
}

/// Pages of their own 1 MB images: the walks of a redaction and of the
/// audit each read every image, which costs its data nothing again.
fn image_pages(n: usize) -> Vec<u8> {
    let mut objects = vec![(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec())];
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 10 + 3 * i)).collect();
    objects.push((
        2,
        format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")).into_bytes(),
    ));
    for i in 0..n {
        let p = 10 + 3 * i as u32;
        objects.push((
            p,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
                 /Resources << /XObject << /I {} 0 R >> >> /Contents {} 0 R >>",
                p + 2,
                p + 1
            )
            .into_bytes(),
        ));
        objects.push((p + 1, stream_obj("", b"q 50 0 0 50 0 0 cm /I Do Q")));
        objects.push((
            p + 2,
            stream_obj(
                "/Type /XObject /Subtype /Image /Width 1024 /Height 1024 \
                 /ColorSpace /DeviceGray /BitsPerComponent 8",
                &vec![128u8; 1 << 20],
            ),
        ));
    }
    build_pdf(&objects)
}

#[test]
fn walks_reading_each_image_once_are_not_charged_its_data_again() {
    let pdf = image_pages(20);
    let limits = Limits::default().with_max_total_decoded_bytes(24 << 20);
    let doc = Document::from_bytes_with_limits(&pdf, limits.clone()).unwrap();
    let regions: Vec<_> = (0..20)
        .map(|i| (i, vec![(80.0, 80.0, 90.0, 90.0)]))
        .collect();
    redact(
        &doc,
        &regions,
        &RedactOptions::new().with_limits(limits.clone()),
    )
    .unwrap();
    let doc = Document::from_bytes_with_limits(&pdf, limits.clone()).unwrap();
    let audit = audit_residuals(&doc, &limits).unwrap();
    assert!(
        audit.incomplete.iter().all(|i| !i.limit),
        "{:?}",
        audit.incomplete
    );
}

/// A resource category that is not a dictionary (here a stream larger
/// than the dictionaries an operation keeps) is read once: each form draw
/// looks up `/ColorSpace` for its `/Default*` spaces, and the stream is
/// not read again at every lookup.
#[test]
fn a_category_that_is_not_a_dictionary_is_read_once() {
    let form = stream_obj(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources 6 0 R",
        b"0 0 0 RG 0 0 10 10 re S",
    );
    let pdf = build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
              /Resources << /XObject << /X 5 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", "/X Do\n".repeat(100).as_bytes())),
        (5, form),
        (6, b"<< /ColorSpace 7 0 R >>".to_vec()),
        (7, stream_obj("", &vec![b'A'; 20 << 20])),
    ]);
    // Few resolutions allowed: 100 draws could not each read it again
    // (three lookups a draw).
    let limits = tight().with_max_reference_depth(200);
    match render(&pdf, limits) {
        Ok(()) => {}
        Err(e) => assert!(!matches!(e, Error::LimitExceeded { .. }), "{e:?}"),
    }
}
