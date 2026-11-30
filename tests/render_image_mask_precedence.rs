//! Which of an image's masks applies (ISO 32000-2 Table 87, §11.6.4.3,
//! §7.3.9): a soft mask — a /SMask stream, or the JPX data's own with
//! /SMaskInData not 0 — overrides /Mask (stencil or colour key), which is
//! then neither applied nor read; a /SMask that is null (or a reference
//! to a missing object, §7.3.10) is no soft mask, and /Mask applies.
//! Synthetic documents; expected colours from those rules: a masked
//! pixel shows the white page, an unmasked one the image's red.

use kasane_pdf::{render_page, Document, Error, Limits, RenderOptions};

/// A PDF of plain objects `objs` (number, body) and object `inner`
/// stored in an object stream (padded with `pad` bytes, so that decoding
/// it costs decoded bytes), with a cross-reference stream; the object
/// stream and the cross-reference stream take the next two numbers.
fn with_object_stream(objs: &[(u32, Vec<u8>)], inner: (u32, &[u8]), pad: usize) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = std::collections::BTreeMap::new();
    for (n, body) in objs {
        offs.insert(*n, out.len());
        out.extend(format!("{n} 0 obj\n").as_bytes());
        out.extend(body);
        out.extend(b"\nendobj\n");
    }
    let top = objs.iter().map(|o| o.0).chain([inner.0]).max().unwrap();
    let (os, xn) = (top + 1, top + 2);
    let header = format!("{} 0 ", inner.0).into_bytes();
    let mut data = header.clone();
    data.extend(inner.1);
    data.extend(vec![b' '; pad + 1]);
    offs.insert(os, out.len());
    out.extend(
        format!(
            "{os} 0 obj\n<< /Type /ObjStm /N 1 /First {} /Length {} >>\nstream\n",
            header.len(),
            data.len()
        )
        .as_bytes(),
    );
    out.extend(&data);
    out.extend(b"\nendstream\nendobj\n");
    let x_off = out.len();
    offs.insert(xn, x_off);
    let row = |t: u8, v: u32, g: u16| {
        [
            t,
            (v >> 24) as u8,
            (v >> 16) as u8,
            (v >> 8) as u8,
            v as u8,
            (g >> 8) as u8,
            g as u8,
        ]
    };
    let mut xs = Vec::new();
    for n in 0..=xn {
        xs.extend(if n == 0 {
            row(0, 0, 0xffff)
        } else if n == inner.0 {
            row(2, os, 0)
        } else if let Some(o) = offs.get(&n) {
            row(1, *o as u32, 0)
        } else {
            row(0, 0, 0)
        });
    }
    out.extend(
        format!(
            "{xn} 0 obj\n<< /Type /XRef /Size {} /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
            xn + 1,
            xs.len()
        )
        .as_bytes(),
    );
    out.extend(&xs);
    out.extend(format!("\nendstream\nendobj\nstartxref\n{x_off}\n%%EOF\n").as_bytes());
    out
}

fn stream_body(dict: &str, data: &[u8]) -> Vec<u8> {
    [
        format!("<< {dict} /Length {} >>\nstream\n", data.len()).as_bytes(),
        data,
        b"\nendstream",
    ]
    .concat()
}

/// A 4 × 4 red image (object 5) drawn over a 10 × 10 page; `extra`:
/// its further entries; `objs`: more objects.
fn page(extra: &str, objs: &[(u32, Vec<u8>)]) -> Vec<(u32, Vec<u8>)> {
    let mut v = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] /Contents 4 0 R \
              /Resources << /XObject << /Im 5 0 R >> >> >>"
                .to_vec(),
        ),
        (4, stream_body("", b"q 10 0 0 10 0 0 cm /Im Do Q")),
        (
            5,
            stream_body(
                &format!(
                    "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB \
                          /BitsPerComponent 8 {extra}"
                ),
                &[255, 0, 0].repeat(16),
            ),
        ),
    ];
    v.extend(objs.iter().cloned());
    v
}

fn plain(objs: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    let top = objs.iter().map(|o| o.0).max().unwrap();
    let mut sorted = objs.to_vec();
    sorted.sort_by_key(|o| o.0);
    for (n, body) in &sorted {
        offs.push((*n, out.len()));
        out.extend(format!("{n} 0 obj\n").as_bytes());
        out.extend(body);
        out.extend(b"\nendobj\n");
    }
    let x = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", top + 1).as_bytes());
    for n in 1..=top {
        match offs.iter().find(|o| o.0 == n) {
            Some((_, o)) => out.extend(format!("{o:010} 00000 n \n").as_bytes()),
            None => out.extend(b"0000000000 65535 f \n"),
        }
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n",
            top + 1
        )
        .as_bytes(),
    );
    out
}

/// A 4 × 4 stencil masking every sample (default /Decode [0 1]: a 1
/// sample is masked, §8.9.6.2).
fn stencil_all() -> Vec<u8> {
    stream_body(
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ImageMask true /BitsPerComponent 1",
        &[0xff; 4],
    )
}

/// A 4 × 4 grey soft mask, opaque everywhere.
fn smask_opaque() -> Vec<u8> {
    stream_body(
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceGray /BitsPerComponent 8",
        &[255; 16],
    )
}

fn centre(pdf: &[u8], limits: Limits, recovering: bool) -> Result<(u8, u8, u8), Error> {
    let d = if recovering {
        Document::from_bytes_recovering_with_limits(pdf, limits.clone())?
    } else {
        Document::from_bytes_with_limits(pdf, limits.clone())?
    };
    let r = render_page(
        &d,
        &d.pages()[0],
        &RenderOptions::new().with_dpi(72.0).with_limits(limits),
    )?;
    let p = r.pixmap().pixel(5, 5).unwrap();
    Ok((p.red(), p.green(), p.blue()))
}

const RED: (u8, u8, u8) = (255, 0, 0);
const WHITE: (u8, u8, u8) = (255, 255, 255);

#[test]
fn a_null_soft_mask_leaves_the_stencil_mask_in_force() {
    // A reference to a null object, a reference to a missing object:
    // no soft mask; the stencil masks everything. (A direct `/SMask
    // null` is a control: the parser drops null entries, §7.3.9.)
    for (smask, extra) in [
        ("/SMask null", vec![]),
        ("/SMask 7 0 R", vec![(7, b"null".to_vec())]),
        ("/SMask 9 0 R", vec![]),
    ] {
        let mut objs = vec![(6, stencil_all())];
        objs.extend(extra);
        let pdf = plain(&page(&format!("/Mask 6 0 R {smask}"), &objs));
        for recovering in [false, true] {
            assert_eq!(
                centre(&pdf, Limits::default(), recovering).unwrap(),
                WHITE,
                "{smask} {recovering}"
            );
        }
    }
    // Control: a soft-mask stream overrides the stencil — red.
    let pdf = plain(&page(
        "/Mask 6 0 R /SMask 7 0 R",
        &[(6, stencil_all()), (7, smask_opaque())],
    ));
    assert_eq!(centre(&pdf, Limits::default(), false).unwrap(), RED);
    // And the stencil alone masks.
    let pdf = plain(&page("/Mask 6 0 R", &[(6, stencil_all())]));
    assert_eq!(centre(&pdf, Limits::default(), false).unwrap(), WHITE);
}

#[test]
fn an_overridden_mask_is_not_read() {
    // A colour key matching red, kept in an object stream that does not
    // fit the decoded-bytes budget: overridden by the /SMask stream, it
    // is ignored — not read, so not refused either.
    let objs = page("/Mask 6 0 R /SMask 7 0 R", &[(7, smask_opaque())]);
    let pdf = with_object_stream(&objs, (6, b"[255 255 0 0 0 0]"), 6000);
    let tight = Limits::default().with_max_total_decoded_bytes(3000);
    for recovering in [false, true] {
        assert_eq!(
            centre(&pdf, tight.clone(), recovering).unwrap(),
            RED,
            "{recovering}"
        );
    }
    // Not overridden, the same key is read: refused under the budget,
    // and with room it masks the red.
    let objs = page("/Mask 6 0 R", &[]);
    let pdf = with_object_stream(&objs, (6, b"[255 255 0 0 0 0]"), 6000);
    assert!(matches!(
        centre(&pdf, tight, false),
        Err(Error::LimitExceeded {
            limit: "max_total_decoded_bytes",
            ..
        })
    ));
    assert_eq!(centre(&pdf, Limits::default(), false).unwrap(), WHITE);
}

#[test]
fn in_a_knockout_group_a_null_soft_mask_is_none_too() {
    // The image drawn in a knockout group over a blue backdrop of that
    // group: its shape (computed without opacity) is the stencil's, so
    // masked everywhere it knocks nothing out and the blue stays. Were
    // the null /SMask taken for a soft mask, the shape would be the
    // whole image and knock the blue out (white).
    let mut objs = page(
        "/Mask 6 0 R /SMask 7 0 R",
        &[(6, stencil_all()), (7, b"null".to_vec())],
    );
    objs[2] = (
        3,
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] /Contents 4 0 R \
          /Resources << /XObject << /K 8 0 R >> >> >>"
            .to_vec(),
    );
    objs[3] = (4, stream_body("", b"/K Do"));
    objs.push((
        8,
        stream_body(
            "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group << /S /Transparency /K true >> \
             /Resources << /XObject << /Im 5 0 R >> /ExtGState << /G << /ca 0.99 >> >> >>",
            b"0 0 1 rg 0 0 10 10 re f /G gs q 10 0 0 10 0 0 cm /Im Do Q",
        ),
    ));
    let pdf = plain(&objs);
    assert_eq!(centre(&pdf, Limits::default(), false).unwrap(), (0, 0, 255));
}

/// A 4 × 4 RGBA JP2 (as tests/render_jpx.rs): red, its right half
/// transparent.
const RGBA_JP2: &[u8] = b"\x00\x00\x00\x0c\x6a\x50\x20\x20\x0d\x0a\x87\x0a\x00\x00\x00\x14\x66\x74\x79\x70\x6a\x70\x32\x20\x00\x00\x00\x00\x6a\x70\x32\x20\x00\x00\x00\x2d\x6a\x70\x32\x68\x00\x00\x00\x16\x69\x68\x64\x72\x00\x00\x00\x04\x00\x00\x00\x04\x00\x04\x07\x07\x00\x00\x00\x00\x00\x0f\x63\x6f\x6c\x72\x01\x00\x00\x00\x00\x00\x10\x00\x00\x00\xb1\x6a\x70\x32\x63\xff\x4f\xff\x51\x00\x32\x00\x00\x00\x00\x00\x04\x00\x00\x00\x04\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x04\x00\x00\x00\x04\x00\x00\x00\x00\x00\x00\x00\x00\x00\x04\x07\x01\x01\x07\x01\x01\x07\x01\x01\x07\x01\x01\xff\x52\x00\x0c\x00\x00\x00\x01\x01\x00\x04\x04\x00\x01\xff\x5c\x00\x04\x40\x40\xff\x64\x00\x25\x00\x01\x43\x72\x65\x61\x74\x65\x64\x20\x62\x79\x20\x4f\x70\x65\x6e\x4a\x50\x45\x47\x20\x76\x65\x72\x73\x69\x6f\x6e\x20\x32\x2e\x35\x2e\x34\xff\x90\x00\x0a\x00\x00\x00\x00\x00\x36\x00\x01\xff\x93\xcf\xb4\x20\x11\x50\x49\x8a\x65\x20\x00\x05\x80\xdf\x80\x20\x14\x00\x5c\xaf\xdf\x80\x90\x1c\x46\xe8\x10\xa9\xcc\x16\x20\xd9\xa0\xf1\x3a\xdf\x5b\x4b\xab\x69\x75\xff\xd9";

#[test]
fn an_embedded_jpx_soft_mask_overrides_an_unread_mask() {
    // /SMaskInData 1: the codestream's alpha is the soft mask; a colour
    // key in an object stream beyond the budget is not read.
    let mut objs = page("", &[]);
    objs[4] = (
        5,
        stream_body(
            "/Type /XObject /Subtype /Image /Width 4 /Height 4 /Filter /JPXDecode /SMaskInData 1 /Mask 6 0 R",
            RGBA_JP2,
        ),
    );
    let pdf = with_object_stream(&objs, (6, b"[255 255 0 0 0 0]"), 6000);
    let tight = Limits::default().with_max_total_decoded_bytes(3000);
    // The left half of that image is opaque red (render_jpx.rs).
    let d = Document::from_bytes_with_limits(&pdf, tight.clone()).unwrap();
    let r = render_page(
        &d,
        &d.pages()[0],
        &RenderOptions::new().with_dpi(72.0).with_limits(tight),
    )
    .unwrap();
    let p = r.pixmap().pixel(2, 5).unwrap();
    assert_eq!((p.red(), p.green(), p.blue()), RED);
}

#[test]
fn recovering_an_invalid_soft_mask_is_none_and_the_stencil_applies() {
    // /SMask /None, a number, a dictionary, a reference to /None: refused
    // strictly; recovering, ignored as if absent — so /Mask applies.
    for (smask, extra) in [
        ("/SMask /None", vec![]),
        ("/SMask 5", vec![]),
        ("/SMask << /Foo 1 >>", vec![]),
        ("/SMask 7 0 R", vec![(7, b"/None".to_vec())]),
    ] {
        let mut objs = vec![(6, stencil_all())];
        objs.extend(extra);
        let pdf = plain(&page(&format!("/Mask 6 0 R {smask}"), &objs));
        assert!(
            matches!(
                centre(&pdf, Limits::default(), false),
                Err(Error::Structure(_))
            ),
            "{smask}"
        );
        assert_eq!(
            centre(&pdf, Limits::default(), true).unwrap(),
            WHITE,
            "{smask}"
        );
    }
}
