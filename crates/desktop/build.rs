//! Packs the icons into one file, which is then built into the program.

fn main() {
    glib_build_tools::compile_resources(
        &["resources"],
        "resources/picha.gresource.xml",
        "picha.gresource",
    );
}
