//! GPUI cannot read the browser's fonts, so the UI face ships in the binary:
//! Inter, as in the desktop app (`assets/fonts`, SIL OFL).
use gpui::App;
use std::borrow::Cow;

pub const FAMILY: &str = "Inter";

pub fn register(cx: &mut App) {
    let fonts = vec![
        Cow::Borrowed(include_bytes!("../../../assets/fonts/Inter-Regular.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf").as_slice()),
    ];
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        web_sys::console::error_1(&format!("Could not load the UI fonts: {error:#}").into());
    }
}
