// Fixture for ci/no-key-attribution.sh, ci/no-engine-attribution.sh and ci/no-engine-event.sh: a
// macro forwards a doc value into an attribute it fills in, so no `doc =` here shows it. Each
// check refuses the attribute, on its line, whatever the macro is given.
macro_rules! documented {
    ($meta:meta) => {
        #[$meta]
        pub fn guided() {}
    };
}
documented!(doc = include_str!("guide.md"));
