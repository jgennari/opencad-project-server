use std::process::Command;

#[test]
fn unsafe_bind_and_invalid_browser_configuration_fail_at_startup() {
    for (key, value, expected) in [
        (
            "PROJECT_SERVER_BIND",
            "0.0.0.0:0",
            "non-loopback binding requires",
        ),
        (
            "PROJECT_SERVER_ALLOWED_ORIGINS",
            "*",
            "exact HTTP(S) origins",
        ),
        (
            "PROJECT_SERVER_ALLOWED_HOSTS",
            "https://example.com",
            "hostname or IP authority",
        ),
        (
            "PROJECT_SERVER_ALLOW_PUBLIC",
            "yes",
            "must be true or false",
        ),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_opencad-project-server"));
        for name in [
            "PROJECT_SERVER_BIND",
            "PROJECT_SERVER_TOKEN",
            "PROJECT_SERVER_ALLOWED_HOSTS",
            "PROJECT_SERVER_ALLOWED_ORIGINS",
            "PROJECT_SERVER_ALLOW_PUBLIC",
            "PROJECT_SERVER_BASE_PATH",
        ] {
            command.env_remove(name);
        }
        let output = command.env(key, value).output().unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{key}: {stderr}");
    }
}
