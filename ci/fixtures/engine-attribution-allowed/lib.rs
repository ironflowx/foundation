// Fixture for ci/no-engine-attribution.sh, which must pass it: a path that goes on after
// `::engine`, a field, a comment and a literal may name it. SubmitAs::engine()
use base64::engine::general_purpose::STANDARD;

pub fn not_the_maker(opened: &Opened) -> &str {
    let _ = (&opened.engine, STANDARD, base64::engine :: general_purpose::URL_SAFE);
    "SubmitAs::engine()"
}
