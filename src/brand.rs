use eframe::egui;

const LOGO: &[u8] = include_bytes!("../assets/logo.png");

pub fn icon() -> egui::IconData {
    let image = image::load_from_memory(LOGO)
        .expect("bundled macbridge logo must be a valid PNG")
        .into_rgba8();
    let (width, height) = image.dimensions();
    egui::IconData { rgba: image.into_raw(), width, height }
}

pub fn texture(ctx: &egui::Context) -> egui::TextureHandle {
    let icon = icon();
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    ctx.load_texture("macbridge-logo", image, egui::TextureOptions::LINEAR)
}
