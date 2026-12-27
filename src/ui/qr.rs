//! QR codes: black on white with a quiet zone in both themes, because cameras expect dark on light.

use std::fmt::Write as _;

use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;
use qrcodegen::{QrCode, QrCodeEcc};

use super::i18n::tr;

/// Modules of white around the code, as the standard asks.
const QUIET: i32 = 4;

/// `value` as an SVG document, or `None` when it is too long for a QR code.
pub fn qr_svg(value: &str) -> Option<String> {
    let code = QrCode::encode_text(value, QrCodeEcc::Medium).ok()?;
    let size = code.size();
    let side = size + QUIET * 2;
    let mut path = String::new();
    for y in 0..size {
        let mut x = 0;
        while x < size {
            let start = x;
            while x < size && code.get_module(x, y) {
                x += 1;
            }
            if x > start {
                let run = x - start;
                let _ = write!(path, "M{} {}h{run}v1h-{run}z", start + QUIET, y + QUIET);
            }
            x += 1;
        }
    }
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {side} {side}\" shape-rendering=\"crispEdges\"><rect width=\"{side}\" height=\"{side}\" fill=\"white\"/><path d=\"{path}\" fill=\"black\"/></svg>"
    ))
}

/// The code of `value` (nothing while it is `None`).
pub fn qr_code(
    test_id: &'static str,
    value: Memo<Option<SharedString>>,
    side: f32,
) -> impl IntoElement {
    let source = computed(move || value.get().and_then(|v| qr_svg(&v)));
    when(
        move || source.with(Option::is_some),
        move || {
            view()
                .test_id(test_id)
                .accessible(true)
                .role(AccessibilityRole::Image)
                .label(move || tr("phones.scan"))
                .app_class("overflow-hidden rounded-lg border border-border")
                .child(
                    svg(move || ImageSrc::svg_markup(&source.get().unwrap_or_default()))
                        .w(px(side))
                        .h(px(side)),
                )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_a_quiet_zone_and_rejects_what_does_not_fit() {
        let svg = qr_svg("byok-remote://v1/pair?x=1").expect("short text fits");
        let size = QrCode::encode_text("byok-remote://v1/pair?x=1", QrCodeEcc::Medium)
            .unwrap()
            .size()
            + QUIET * 2;
        assert!(svg.contains(&format!("viewBox=\"0 0 {size} {size}\"")));
        // The finder pattern's top edge starts right after the quiet zone.
        assert!(svg.contains("M4 4h7v1h-7z"));
        assert!(qr_svg(&"x".repeat(4000)).is_none());
    }
}
