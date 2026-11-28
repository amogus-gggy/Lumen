use std::env;

fn main() {
    let lib = env::var("LUMEN_X11_LIB").expect("LUMEN_X11_LIB must point at the Lumen X11 libraries");
    println!("cargo:rustc-link-search=native={lib}");
    for name in ["X11", "xcb", "Xau", "Xdmcp", "Xext", "Xrender", "z"] {
        println!("cargo:rustc-link-lib=static={name}");
    }
    println!("cargo:rerun-if-env-changed=LUMEN_X11_LIB");
}
