//! Soft masks with `/Matte` (ISO 32000-1 §11.6.5.3): the image's colour
//! was preblended with the matte colour, c′ = m + α·(c − m), and is
//! un-blended before compositing. A 2 × 1 RGB image drawn over a white
//! 200 × 100 pt page at 72 dpi: sample 1 is opaque red, sample 2 is
//! black under α = 128, preblended with a white matte (c′ = 127).

mod common;

use common::{build_pdf, stream_obj};
use kasane_pdf::{render_page, Document, Error, RenderOptions, RenderedPage};

fn page(image: &str, image_data: &[u8], mask: &str, mask_data: &[u8]) -> Vec<u8> {
    build_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] \
              /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ),
        (4, stream_obj("", b"q 200 0 0 100 0 0 cm /Im Do Q")),
        (
            5,
            stream_obj(
                &format!("/Type /XObject /Subtype /Image /BitsPerComponent 8 {image} /SMask 6 0 R"),
                image_data,
            ),
        ),
        (
            6,
            stream_obj(
                &format!(
                    "/Type /XObject /Subtype /Image /ColorSpace /DeviceGray /BitsPerComponent 8 {mask}"
                ),
                mask_data,
            ),
        ),
    ])
}

const RGB: &str = "/Width 2 /Height 1 /ColorSpace /DeviceRGB";
const IMAGE: &[u8] = &[255, 0, 0, 127, 127, 127];
const MASK: &[u8] = &[255, 128];

fn render(pdf: &[u8]) -> Result<RenderedPage, Error> {
    let d = Document::from_bytes(pdf).unwrap();
    render_page(&d, &d.pages()[0], &RenderOptions::default())
}

fn px(r: &RenderedPage, x: u32, y: u32) -> (u8, u8, u8) {
    let p = r.pixmap().pixel(x, y).unwrap();
    (p.red(), p.green(), p.blue())
}

fn near(a: (u8, u8, u8), b: (u8, u8, u8)) -> bool {
    [(a.0, b.0), (a.1, b.1), (a.2, b.2)]
        .iter()
        .all(|(x, y)| x.abs_diff(*y) <= 2)
}

#[test]
fn a_matte_colour_is_unblended() {
    let r = render(&page(RGB, IMAGE, "/Width 2 /Height 1 /Matte [1 1 1]", MASK)).unwrap();
    assert_eq!(px(&r, 50, 50), (255, 0, 0));
    // Black at α 128/255 over white: (1 − α)·255 = 127. Without the
    // un-blending the preblended grey would be composited: 191.
    let p = px(&r, 150, 50);
    assert!(near(p, (127, 127, 127)), "{p:?}");
    // The same image without /Matte composites the samples as they are.
    let r = render(&page(RGB, IMAGE, "/Width 2 /Height 1", MASK)).unwrap();
    let p = px(&r, 150, 50);
    assert!(near(p, (191, 191, 191)), "{p:?}");
}

#[test]
fn the_matte_is_read_through_the_decode_array() {
    // /Decode [1 0] per component: the stored samples are the inverted
    // colour, the matte (white, 1) is sample 0, the preblended black
    // (c′ = 127 as colour) is stored as 128.
    let r = render(&page(
        &format!("{RGB} /Decode [1 0 1 0 1 0]"),
        &[0, 255, 255, 128, 128, 128],
        "/Width 2 /Height 1 /Matte [1 1 1]",
        MASK,
    ))
    .unwrap();
    assert_eq!(px(&r, 50, 50), (255, 0, 0));
    let p = px(&r, 150, 50);
    assert!(near(p, (127, 127, 127)), "{p:?}");
}

#[test]
fn an_opaque_or_transparent_sample_is_left_as_it_is() {
    // α 255: c′ = c; α 0: nothing shows, whatever the colour.
    let r = render(&page(
        RGB,
        &[0, 0, 255, 0, 0, 0],
        "/Width 2 /Height 1 /Matte [1 1 1]",
        &[255, 0],
    ))
    .unwrap();
    assert_eq!(px(&r, 50, 50), (0, 0, 255));
    assert_eq!(px(&r, 150, 50), (255, 255, 255));
}

#[test]
fn a_matte_that_does_not_fit_the_image_is_refused() {
    // One number for three colour components.
    let e = render(&page(RGB, IMAGE, "/Width 2 /Height 1 /Matte [1]", MASK)).unwrap_err();
    assert!(matches!(e, Error::Structure(_)), "{e:?}");
    // A mask of another size than the image (§11.6.5.3 requires the same).
    let e = render(&page(
        RGB,
        IMAGE,
        "/Width 1 /Height 1 /Matte [1 1 1]",
        &[128],
    ))
    .unwrap_err();
    assert!(matches!(e, Error::Structure(_)), "{e:?}");
}

#[test]
fn an_indexed_image_with_a_matte_is_not_unblended() {
    let e = render(&page(
        "/Width 2 /Height 1 /ColorSpace [/Indexed /DeviceRGB 1 <FF0000000000>]",
        &[0, 1],
        "/Width 2 /Height 1 /Matte [1]",
        MASK,
    ))
    .unwrap_err();
    assert!(matches!(e, Error::Unsupported { .. }), "{e:?}");
}
