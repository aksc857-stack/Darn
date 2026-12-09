//! The dxc defines a build of the replacement shaders takes, and whether outputs a build
//! made with another set can be kept.

/// The dxc define (not an environment variable) that compiles the replacements' `rt_count()` atomics in.
pub const RT_COUNTS: &str = "DARNER_RT_COUNTS";

/// The defines for a build with the `darner` package's own `diagnostics` feature on or off
/// (`darner-gpu/diagnostics` alone does not count): the ray tracing counters (`rt_count` in the
/// replacements) are compiled only into diagnostics builds.
pub fn defines(diagnostics: bool) -> Vec<String> {
    if diagnostics {
        vec![format!("-D{RT_COUNTS}")]
    } else {
        Vec::new()
    }
}

/// What the stamp file beside the outputs holds for `defines`.
pub fn stamp(defines: &[String]) -> String {
    defines.join("\n")
}

/// Whether outputs whose stamp file says `previous` (none when there is no stamp or it cannot
/// be read) were compiled with `defines`; when not, every replacement is compiled again.
pub fn same(defines: &[String], previous: Option<&str>) -> bool {
    previous == Some(stamp(defines).as_str())
}
