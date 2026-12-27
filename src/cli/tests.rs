use super::mcp::{parse_key_value_pairs, sanitize_optional_oauth_endpoint};
use super::*;
use crate::core::config::data::{CustomProvider, CustomTheme};
use crate::utils::test_utils::with_test_config_env;
use std::fs;

mod test_helpers {
    use super::*;

    pub(super) fn parse_args(argv: &[&str]) -> Args {
        Args::try_parse_from(argv)
            .unwrap_or_else(|err| panic!("argv={argv:?} should parse successfully: {err}"))
    }

    pub(super) fn assert_optional_flag_value(
        actual: Option<&str>,
        expected: Option<&str>,
        flag_name: &str,
        argv: &[&str],
    ) {
        assert_eq!(
            actual, expected,
            "unexpected value for {flag_name} when parsing argv={argv:?}"
        );
    }

    pub(super) fn assert_provider_add_command(
        args: Args,
        expected_provider: Option<&str>,
        expected_advanced: bool,
        argv: &[&str],
    ) {
        match args.command {
            Some(Commands::Provider {
                command: ProviderCommands::Add { provider, advanced },
            }) => {
                assert_eq!(
                    provider.as_deref(),
                    expected_provider,
                    "unexpected provider shortcut for argv={argv:?}"
                );
                assert_eq!(
                    advanced, expected_advanced,
                    "unexpected advanced flag for argv={argv:?}"
                );
            }
            _ => panic!("expected provider add subcommand for argv={argv:?}"),
        }
    }
}

use test_helpers::{assert_optional_flag_value, assert_provider_add_command, parse_args};

#[test]
fn test_character_flag_parsing() {
    let cases: [(&[&str], Option<&str>); 4] = [
        (&["chabeau", "-c", "alice"], Some("alice")),
        (&["chabeau", "--character", "bob"], Some("bob")),
        (&["chabeau"], None),
        (
            &["chabeau", "-c", "path/to/card.json"],
            Some("path/to/card.json"),
        ),
    ];

    for (argv, expected_character) in cases {
        let args = parse_args(argv);
        assert_optional_flag_value(
            args.character.as_deref(),
            expected_character,
            "character",
            argv,
        );
    }
}

#[test]
fn resume_accepts_startup_flags_before_it() {
    let args = parse_args(&["chabeau", "--disable-mcp", "resume"]);
    assert!(matches!(args.command, Some(Commands::Resume { .. })));
    assert!(args.disable_mcp);
}

#[test]
fn test_persona_flag_parsing() {
    let cases: [(&[&str], Option<&str>); 2] = [
        (&["chabeau", "--persona", "alice-dev"], Some("alice-dev")),
        (&["chabeau"], None),
    ];

    for (argv, expected_persona) in cases {
        let args = parse_args(argv);
        assert_optional_flag_value(args.persona.as_deref(), expected_persona, "persona", argv);
    }
}

#[test]
fn test_persona_flag_with_other_flags() {
    // Test persona flag combined with model, provider, and character
    let args = Args::try_parse_from([
        "chabeau",
        "--persona",
        "alice-dev",
        "-m",
        "gpt-4",
        "-p",
        "openai",
        "-c",
        "alice",
    ])
    .unwrap();
    assert_eq!(args.persona, Some("alice-dev".to_string()));
    assert_eq!(args.model, Some("gpt-4".to_string()));
    assert_eq!(args.provider, Some("openai".to_string()));
    assert_eq!(args.character, Some("alice".to_string()));
}

#[test]
fn test_preset_flag_parsing() {
    let cases: [(&[&str], Option<&str>); 2] = [
        (&["chabeau", "--preset", "focus"], Some("focus")),
        (&["chabeau"], None),
    ];

    for (argv, expected_preset) in cases {
        let args = parse_args(argv);
        assert_optional_flag_value(args.preset.as_deref(), expected_preset, "preset", argv);
    }
}

#[test]
fn test_disable_mcp_flag_parsing() {
    let cases: [(&[&str], bool); 3] = [
        (&["chabeau", "-d"], true),
        (&["chabeau", "--disable-mcp"], true),
        (&["chabeau"], false),
    ];

    for (argv, expected_disable_mcp) in cases {
        let args = parse_args(argv);
        assert_eq!(
            args.disable_mcp, expected_disable_mcp,
            "unexpected disable_mcp value for argv={argv:?}"
        );
    }
}

#[test]
fn test_disable_tools_flag_parsing() {
    let cases: [(&[&str], bool); 3] = [
        (&["chabeau", "--disable-tools"], true),
        (&["chabeau", "--disable-tools", "--disable-mcp"], true),
        (&["chabeau"], false),
    ];

    for (argv, expected_disable_tools) in cases {
        let args = parse_args(argv);
        assert_eq!(
            args.disable_tools, expected_disable_tools,
            "unexpected disable_tools value for argv={argv:?}"
        );
    }
}

#[test]
fn test_service_command_parsing() {
    match parse_args(&["chabeau", "service", "list"]).command {
        Some(Commands::Service {
            command: ServiceCommands::List,
        }) => {}
        _ => panic!("expected service list command"),
    }
    match parse_args(&["chabeau", "service", "add", "brave"]).command {
        Some(Commands::Service {
            command: ServiceCommands::Add { service },
        }) => assert_eq!(service, "brave"),
        _ => panic!("expected service add command"),
    }
    match parse_args(&["chabeau", "service", "remove", "brave"]).command {
        Some(Commands::Service {
            command: ServiceCommands::Remove { service },
        }) => assert_eq!(service, "brave"),
        _ => panic!("expected service remove command"),
    }
}

#[test]
fn test_provider_add_command_parsing() {
    let cases: [(&[&str], Option<&str>, bool); 3] = [
        (&["chabeau", "provider", "add"], None, false),
        (&["chabeau", "provider", "add", "-a"], None, true),
        (&["chabeau", "provider", "add", "poe"], Some("poe"), false),
    ];

    for (argv, expected_provider, expected_advanced) in cases {
        let args = parse_args(argv);
        assert_provider_add_command(args, expected_provider, expected_advanced, argv);
    }
}

/// Parses `argv` and asserts that its subcommand matches the pattern.
macro_rules! assert_command {
    ([$($arg:literal),+], $pattern:pat $(, $guard:expr)? $(,)?) => {{
        let argv = ["chabeau", $($arg),+];
        match parse_args(&argv).command.expect("subcommand") {
            $pattern $(if $guard)? => {}
            _ => panic!("unexpected command for argv={argv:?}"),
        }
    }};
}

#[test]
fn test_provider_token_command_parsing() {
    assert_command!(
        ["provider", "token", "add", "openai"],
        Commands::Provider {
            command: ProviderCommands::Token {
                command: ProviderTokenCommands::Add { provider }
            }
        },
        provider == "openai"
    );
    assert_command!(
        ["provider", "token", "list"],
        Commands::Provider {
            command: ProviderCommands::Token {
                command: ProviderTokenCommands::List { provider: None }
            }
        }
    );
}

#[test]
fn test_mcp_command_parsing() {
    assert_command!(
        ["mcp", "add", "--advanced"],
        Commands::Mcp {
            command: McpCommands::Add { advanced: true }
        }
    );
    assert_command!(
        ["mcp", "edit", "agpedia"],
        Commands::Mcp {
            command: McpCommands::Edit {
                server,
                advanced: false
            }
        },
        server == "agpedia"
    );
    assert_command!(
        ["mcp", "edit", "agpedia", "--advanced"],
        Commands::Mcp {
            command: McpCommands::Edit {
                server,
                advanced: true
            }
        },
        server == "agpedia"
    );
    assert_command!(
        ["mcp", "token", "add", "agpedia"],
        Commands::Mcp {
            command: McpCommands::Token {
                command: McpTokenCommands::Add { server }
            }
        },
        server == "agpedia"
    );
    assert_command!(
        ["mcp", "token", "list"],
        Commands::Mcp {
            command: McpCommands::Token {
                command: McpTokenCommands::List { server: None }
            }
        }
    );
    assert_command!(
        ["mcp", "oauth", "add", "agpedia"],
        Commands::Mcp {
            command: McpCommands::Oauth {
                command: McpOauthCommands::Add {
                    server,
                    advanced: false,
                    scope: None,
                    port: None
                }
            }
        },
        server == "agpedia"
    );
    assert_command!(
        ["mcp", "oauth", "add", "agpedia", "-a", "--scope", "a b", "--port", "8123"],
        Commands::Mcp {
            command: McpCommands::Oauth {
                command: McpOauthCommands::Add {
                    server,
                    advanced: true,
                    scope: Some(scope),
                    port: Some(8123)
                }
            }
        },
        server == "agpedia" && scope == "a b"
    );
    assert_command!(
        ["mcp", "oauth", "list"],
        Commands::Mcp {
            command: McpCommands::Oauth {
                command: McpOauthCommands::List { server: None }
            }
        }
    );
}

#[test]
fn test_parse_key_value_pairs_accepts_headers() {
    let pairs = parse_key_value_pairs("A=1, B = two", "header entry", "Header name")
        .expect("pairs should parse");
    assert_eq!(pairs.get("A").map(String::as_str), Some("1"));
    assert_eq!(pairs.get("B").map(String::as_str), Some("two"));
}

#[test]
fn test_sanitize_optional_oauth_endpoint_drops_invalid_registration_endpoint() {
    let mut registration_endpoint = Some("http://auth.example.com/register".to_string());

    sanitize_optional_oauth_endpoint(
        "registration_endpoint",
        &mut registration_endpoint,
        "Ignoring registration endpoint and continuing without automatic client registration.",
    );

    assert!(registration_endpoint.is_none());
}

#[test]
fn test_sanitize_optional_oauth_endpoint_keeps_loopback_http_registration_endpoint() {
    let mut registration_endpoint = Some("http://127.0.0.1:8080/register".to_string());

    sanitize_optional_oauth_endpoint(
        "registration_endpoint",
        &mut registration_endpoint,
        "Ignoring registration endpoint and continuing without automatic client registration.",
    );

    assert_eq!(
        registration_endpoint.as_deref(),
        Some("http://127.0.0.1:8080/register")
    );
}

#[test]
fn test_sanitize_optional_oauth_endpoint_keeps_absent_endpoint() {
    let mut revocation_endpoint = None;

    sanitize_optional_oauth_endpoint(
        "revocation_endpoint",
        &mut revocation_endpoint,
        "Skipping token revocation metadata for this grant.",
    );

    assert!(revocation_endpoint.is_none());
}

#[test]
fn test_parse_key_value_pairs_rejects_invalid_entry() {
    let err = parse_key_value_pairs("A", "header entry", "Header name")
        .expect_err("invalid pair should fail");
    assert_eq!(
        err.to_string(),
        "Invalid header entry 'A'. Expected KEY=VALUE."
    );
}

#[test]
fn test_resolve_provider_id_builtin_and_custom() {
    with_test_config_env(|_| {
        Config::mutate(|config| {
            config.add_custom_provider(CustomProvider::new(
                "custom".to_string(),
                "Custom".to_string(),
                "https://example.com".to_string(),
                None,
            ));
            Ok(())
        })
        .unwrap();

        let config = Config::load().unwrap();
        assert_eq!(
            resolve_provider_id(&config, "OpenAI"),
            Some("openai".to_string())
        );
        assert_eq!(
            resolve_provider_id(&config, "CUSTOM"),
            Some("custom".to_string())
        );
        assert!(resolve_provider_id(&config, "unknown").is_none());
    });
}

#[test]
fn test_resolve_theme_id_builtin_and_custom() {
    with_test_config_env(|_| {
        Config::mutate(|config| {
            config.custom_themes.push(CustomTheme {
                id: "sunset".to_string(),
                display_name: "Sunset".to_string(),
                background: None,
                cursor_color: None,
                user_prefix: None,
                user_text: None,
                assistant_text: None,
                system_text: None,
                app_info_prefix: None,
                app_info_prefix_style: None,
                app_info_text: None,
                app_warning_prefix: None,
                app_warning_prefix_style: None,
                app_warning_text: None,
                app_error_prefix: None,
                app_error_prefix_style: None,
                app_error_text: None,
                app_log_prefix: None,
                app_log_prefix_style: None,
                app_log_text: None,
                title: None,
                streaming_indicator: None,
                selection_highlight: None,
                input_border: None,
                input_title: None,
                input_text: None,
                input_cursor_modifiers: None,
            });
            Ok(())
        })
        .unwrap();

        let config = Config::load().unwrap();
        assert_eq!(resolve_theme_id(&config, "Dark"), Some("dark".to_string()));
        assert_eq!(
            resolve_theme_id(&config, "sunset"),
            Some("sunset".to_string())
        );
        assert!(resolve_theme_id(&config, "unknown").is_none());
    });
}

#[test]
fn test_persona_validation_with_valid_config() {
    use crate::core::config::data::{Config, Persona};

    // Create a config with test personas
    let config = Config {
        personas: vec![
            Persona {
                id: "alice-dev".to_string(),
                display_name: "Alice".to_string(),
                bio: Some("You are talking to Alice, a senior developer.".to_string()),
            },
            Persona {
                id: "bob-student".to_string(),
                display_name: "Bob".to_string(),
                bio: None,
            },
        ],
        ..Default::default()
    };

    // Test valid persona validation
    assert!(validate_persona("alice-dev", &config).is_ok());
    assert!(validate_persona("bob-student", &config).is_ok());
}

#[test]
fn test_cli_set_default_model_with_mixed_case_provider() {
    with_test_config_env(|_| {
        let args =
            Args::try_parse_from(["chabeau", "set", "default-model", "OpenAI", "gpt-4o"]).unwrap();

        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(handle_args(args))
            .expect("CLI command should succeed");

        let config = Config::load().expect("config should load");
        assert_eq!(
            config.get_default_model("openai"),
            Some(&"gpt-4o".to_string())
        );
        assert_eq!(
            config.get_default_model("OpenAI"),
            Some(&"gpt-4o".to_string())
        );
    });
}

#[test]
fn test_cli_set_default_character_with_cached_service() {
    with_test_config_env(|config_root| {
        let cards_dir = config_root.join("chabeau").join("cards");
        fs::create_dir_all(&cards_dir).unwrap();

        let card_json = serde_json::json!({
            "spec": "chara_card_v2",
            "spec_version": "2.0",
            "data": {
                "name": "Alice",
                "description": "Test character",
                "personality": "Friendly",
                "scenario": "Testing",
                "first_mes": "Hello from cache!",
                "mes_example": ""
            }
        });

        fs::write(cards_dir.join("alice.json"), card_json.to_string()).unwrap();

        let args = Args::try_parse_from([
            "chabeau",
            "set",
            "default-character",
            "openai",
            "gpt-4",
            "Alice",
        ])
        .unwrap();

        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(handle_args(args))
            .expect("CLI command should succeed");

        let config = Config::load().expect("config should load");
        assert_eq!(
            config.get_default_character("openai", "gpt-4"),
            Some(&"Alice".to_string())
        );
    });
}

#[test]
fn files_can_be_attached_to_a_chat_or_a_single_message() {
    let files = |paths: &[PathBuf]| -> Vec<String> {
        paths
            .iter()
            .map(|path| path.display().to_string())
            .collect()
    };
    let args = parse_args(&["chabeau", "-a", "a.pdf", "--attach", "b.png"]);
    assert!(args.command.is_none());
    assert_eq!(files(&args.attach), ["a.pdf", "b.png"]);

    let args = parse_args(&["chabeau", "resume", "-a", "a.pdf"]);
    let Some(Commands::Resume { attach }) = args.command else {
        panic!("expected resume");
    };
    assert_eq!(files(&attach), ["a.pdf"]);

    let args = parse_args(&["chabeau", "say", "-a", "a.pdf", "What", "is", "this?"]);
    let Some(Commands::Say { prompt, attach }) = args.command else {
        panic!("expected say");
    };
    assert_eq!(files(&attach), ["a.pdf"]);
    assert_eq!(prompt.join(" "), "What is this?");
}

#[test]
fn oauth_clients_with_a_secret_are_only_reused_for_the_same_server() {
    use super::mcp::reusable_oauth_client;
    use crate::core::mcp_auth::McpOAuthGrant;
    use crate::core::oauth::OAuthDiscovery;

    let discovery = |server: &str| OAuthDiscovery {
        metadata: serde_json::from_value(serde_json::json!({
            "issuer": server,
            "token_endpoint": format!("{server}/token"),
        }))
        .unwrap(),
        resource: "https://mcp.example".into(),
        scopes: Vec::new(),
    };
    let mut grant: McpOAuthGrant = serde_json::from_value(serde_json::json!({
        "access_token": "a",
        "client_id": "id",
        "client_secret": "s",
        "issuer": "https://a.example",
        "token_endpoint": "https://a.example/token",
    }))
    .unwrap();
    let client = reusable_oauth_client(Some(&grant), &discovery("https://a.example"));
    assert_eq!(client.unwrap().id, "id");
    assert!(reusable_oauth_client(Some(&grant), &discovery("https://b.example")).is_none());
    assert!(reusable_oauth_client(None, &discovery("https://a.example")).is_none());
    grant.client_secret = None;
    assert!(reusable_oauth_client(Some(&grant), &discovery("https://a.example")).is_none());
}
