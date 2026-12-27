use enzui_core::localization::{self, CatalogBuilder, Localizer};

include!(concat!(env!("OUT_DIR"), "/embedded_locales.rs"));

#[must_use]
pub fn from_environment() -> Localizer {
    let mut catalog = CatalogBuilder::new();
    for (locale, source) in LOCALES {
        if locale == "en-US" {
            catalog
                .add_resource(locale, source)
                .expect("valid English catalog");
        } else if let Err(error) = catalog.add_resource(locale, source) {
            eprintln!("warning: skipping invalid locale {locale:?}: {error}");
        }
    }
    Localizer::new(
        catalog.build(),
        localization::preferred_locales(),
        localization::Locale::default(),
    )
}

pub(crate) fn tr(key: &'static str) -> String {
    localization::text(key)
}

pub(crate) fn tr_with(key: &'static str, arguments: &[(&str, &str)]) -> String {
    let mut values = localization::Arguments::new();
    for (name, value) in arguments {
        values.set(*name, *value);
    }
    localization::text_with(key, &values)
}
