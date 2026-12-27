use evernook_host::{run_cli, run_mcp};

#[test]
fn lightweight_entry_only_accepts_read_only_mcp_options() {
    for words in [
        vec!["agent-submit", "folder"],
        vec!["rpc", "capture"],
        vec!["--capture", "normal"],
        vec!["mcp"],
        vec!["--token-file", "x", "--token-file", "y"],
    ] {
        let args = words.into_iter().map(String::from).collect::<Vec<_>>();
        assert_eq!(run_mcp(&args).unwrap_err().0, "invalid_arguments");
    }
}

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
        vec!["agent-sync", "wrong", "log", "--privacy", "normal"],
        vec!["dsh-sync", "log"],
        vec!["dsh-sync", "log", "--privacy", "secret"],
        vec!["dsh-turn", "session", "turn"],
    ] {
        let command = args.into_iter().map(String::from).collect::<Vec<_>>();
        let error = run_cli(&command).unwrap_err();
        assert!(matches!(
            error.0.as_str(),
            "invalid_arguments" | "invalid_port" | "invalid_privacy"
        ));
    }
}

#[test]
fn only_listener_options_allow_an_ephemeral_port() {
    let args = ["--port=0".to_string(), "root".into(), "--jobs".into()];
    let options = evernook_host::Options::parse(&args, 1, &["--port"], &["--jobs"]).unwrap();
    assert_eq!(options.positional, ["root"]);
    assert_eq!(options.get("--jobs"), Some(""));
    assert!(options.port().is_err());
    assert_eq!(options.port_or(18765, true).unwrap(), 0);
    let absent = evernook_host::Options::parse(&[], 0, &[], &[]).unwrap();
    assert_eq!(absent.port_or(18765, true).unwrap(), 18765);
    assert_eq!(absent.port().unwrap(), 8764);
}
