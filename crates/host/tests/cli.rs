use evernook_host::run_cli;

#[test]
fn bad_options_cannot_enable_writes_or_bypass_the_token_file() {
    for args in [
        vec!["mcp", "--capture", "normal"],
        vec!["mcp", "--token-file", "x", "--token-file", "y"],
        vec!["mcp", "--port", "0"],
        vec!["rpc", "context", "--port", "65536"],
        vec!["agent-hook", "folder", "--port", "8764"],
        vec!["agent-submit", "a", "b"],
        vec!["connect", "root", "codex", "--capture", "secret"],
    ] {
        let command = args.into_iter().map(String::from).collect::<Vec<_>>();
        let error = run_cli(&command).unwrap_err();
        assert!(matches!(
            error.0.as_str(),
            "invalid_arguments" | "invalid_port" | "invalid_privacy"
        ));
    }
}
