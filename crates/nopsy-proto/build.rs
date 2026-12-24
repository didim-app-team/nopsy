fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 시스템 protoc 없이 빌드되도록 벤더링된 바이너리를 쓴다.
    // SAFETY: build script는 단일 스레드로 실행된다.
    unsafe { std::env::set_var("PROTOC", protoc_bin_vendored::protoc_bin_path()?) };
    tonic_prost_build::configure()
        .compile_protos(&["proto/rbln_services.proto", "proto/podresources.proto"], &["proto"])?;
    println!("cargo:rerun-if-changed=proto");
    Ok(())
}
