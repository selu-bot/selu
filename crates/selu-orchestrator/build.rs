fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Use protox to compile without requiring an external protoc binary
    let file_descriptor = protox::compile(["proto/capability.proto"], ["proto/"])?;

    tonic_prost_build::configure()
        // The orchestrator is a gRPC client only; the server side is generated
        // for the in-process stand-in the tests use instead of a container.
        .build_server(true)
        .build_client(true)
        .compile_fds(file_descriptor)?;

    Ok(())
}
