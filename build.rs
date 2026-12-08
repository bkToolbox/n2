// This build.rs is only used for compiling the frontend protobuf when building with cargo.
// It is not used when building with soong.

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "linux" && target_env == "gnu" {
        println!("cargo:rustc-link-lib=dylib=gcc_s");
    }

    protobuf_codegen::Codegen::new()
        .pure()
        // All inputs and imports from the inputs must reside in `includes` directories.
        .includes(&["src/"])
        // Inputs must reside in some of include paths.
        .input("src/frontend.proto")
        // Specify output directory relative to Cargo output directory.
        .cargo_out_dir("ninja_frontend_protos")
        .run_from_script();
}
