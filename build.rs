//! Lets Rino find the library that runs a model on the GPU: in Rino.app, or next to a
//! bare program.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for place in ["@executable_path/../Frameworks", "@executable_path"] {
        println!("cargo:rustc-link-arg-bins=-Wl,-rpath,{place}");
    }
}
