fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=app-icon.rc");
        println!("cargo:rerun-if-changed=assets/app-icon/ITerm.ico");
        embed_resource::compile_for("app-icon.rc", ["desktop-gpui"], embed_resource::NONE)
            .manifest_required()
            .expect("failed to embed the Windows application icon");
    }
}
