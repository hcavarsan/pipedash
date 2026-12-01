use super::*;

const KUBECONFIG: &str = "apiVersion: v1\nkind: Config\ncurrent-context: c\ncontexts:\n- name: c\n  context: {cluster: k, user: u}\nclusters:\n- name: k\n  cluster: {server: 'https://example.invalid'}\nusers:\n- name: u\n  user:\n    exec: {apiVersion: client.authentication.k8s.io/v1beta1, command: helper}\n";

#[test]
fn exec_auth_is_rejected_only_on_mobile() {
    let kubeconfig = Kubeconfig::from_yaml(KUBECONFIG).unwrap();
    assert!(ensure_supported_auth(&kubeconfig, None, false).is_ok());
    assert!(matches!(
        ensure_supported_auth(&kubeconfig, None, true),
        Err(PluginError::NotSupported(_))
    ));
}

#[test]
fn missing_files_are_reported() {
    assert!(matches!(
        read_kubeconfigs(&["/nonexistent/kubeconfig".into()]),
        Err(PluginError::InvalidConfig(_))
    ));
}

const TWO_CONTEXTS: &str = "apiVersion: v1\nkind: Config\nclusters:\n- name: c\n  cluster:\n    server: https://127.0.0.1:6443\ncontexts:\n- name: ctx\n  context:\n    cluster: c\n    user: u\n- name: other\n  context:\n    cluster: c\n    user: u\ncurrent-context: ctx\nusers:\n- name: u\n  user:\n    token: t\n";

const DUPLICATE_CONTEXTS: &str = "apiVersion: v1\nkind: Config\ncontexts:\n- name: zeta\n  context: {cluster: c, user: u}\n- name: alpha\n  context: {cluster: c, user: u}\n- name: zeta\n  context: {cluster: c, user: u}\n";

const SECRET: &str = "users: {token: s3cr3t-value";

fn config(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

#[test]
fn pasted_content_wins_over_a_configured_path() {
    let source = KubeconfigSource::from_config(
        &config(&[("path", "/a/one"), ("token", "apiVersion: v1")]),
        "path",
    );

    assert_eq!(
        source,
        KubeconfigSource::Content("apiVersion: v1".to_string())
    );
}

#[test]
fn blank_content_falls_back_to_the_split_and_trimmed_path() {
    let value = if cfg!(windows) {
        "/a/one; /a/two ;;"
    } else {
        "/a/one: /a/two ::"
    };
    let source =
        KubeconfigSource::from_config(&config(&[("path", value), ("token", "  \n ")]), "path");

    assert_eq!(
        source,
        KubeconfigSource::Path(vec!["/a/one".to_string(), "/a/two".to_string()])
    );
}

#[test]
fn a_variable_holding_several_files_expands_to_each_file() {
    let separator = if cfg!(windows) { ";" } else { ":" };
    std::env::set_var(
        "PIPEDASH_TEST_KUBECONFIG_LIST",
        ["/a/one", " /a/two ", ""].join(separator),
    );
    let value = ["$PIPEDASH_TEST_KUBECONFIG_LIST", "/a/three"].join(separator);

    assert_eq!(
        KubeconfigSource::from_config(&config(&[("path", &value)]), "path"),
        KubeconfigSource::Path(vec![
            "/a/one".to_string(),
            "/a/two".to_string(),
            "/a/three".to_string()
        ])
    );
}

#[test]
fn missing_or_blank_path_falls_back_to_the_default() {
    let default = KubeconfigSource::Path(kubeconfig_paths(&default_kubeconfig_path()));

    assert_eq!(KubeconfigSource::from_config(&config(&[]), "path"), default);
    assert_eq!(
        KubeconfigSource::from_config(&config(&[("path", " ")]), "path"),
        default
    );
}

#[test]
fn pasted_content_is_never_printed() {
    let source = KubeconfigSource::from_config(&config(&[("token", SECRET)]), "path");

    assert_eq!(format!("{source:?}"), "Content(<redacted>)");
    assert!(!source.describe().contains("s3cr3t-value"));
}

#[test]
fn pasted_content_loads_without_touching_the_filesystem() {
    let kubeconfig = KubeconfigSource::Content(TWO_CONTEXTS.to_string())
        .load()
        .unwrap();

    assert_eq!(kubeconfig.contexts.len(), 2);
}

#[test]
fn invalid_pasted_content_is_rejected_without_echoing_it() {
    let error = KubeconfigSource::Content(SECRET.to_string())
        .load()
        .unwrap_err();

    assert!(matches!(&error, PluginError::InvalidConfig(_)), "{error:?}");
    assert!(!error.to_string().contains("s3cr3t-value"), "{error}");
}

#[tokio::test]
async fn available_contexts_are_sorted_and_deduplicated() {
    let contexts = available_contexts(
        || parse_kubeconfig_content(DUPLICATE_CONTEXTS),
        "src".into(),
    )
    .await
    .unwrap();

    assert_eq!(contexts, ["alpha", "zeta"]);
}

#[tokio::test]
async fn a_kubeconfig_without_contexts_names_its_source() {
    let error = available_contexts(
        || parse_kubeconfig_content("apiVersion: v1\nkind: Config\n"),
        "/a/one".into(),
    )
    .await
    .unwrap_err();

    assert!(matches!(&error, PluginError::InvalidConfig(message) if message.contains("/a/one")));
}

#[test]
fn namespaces_are_dns_labels_of_at_most_63_characters() {
    assert!(is_namespace("team-apps"));
    assert!(is_namespace("a-1"));
    assert!(is_namespace(&"a".repeat(63)));
    for rejected in ["", "-a", "a-", "A", "a_b", "a.b", &"a".repeat(64)] {
        assert!(!is_namespace(rejected), "{rejected:?} must be rejected");
    }
}

#[test]
fn resource_names_are_dot_separated_dns_labels() {
    assert!(is_resource_name("web.v2"));
    assert!(is_resource_name("app"));
    for rejected in ["", "..", "a..b", ".a", "a.", "A", "a_b", &"a".repeat(254)] {
        assert!(!is_resource_name(rejected), "{rejected:?} must be rejected");
    }
}

fn spawn_untrusted_api_server() -> u16 {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert = rustls::pki_types::CertificateDer::from(
        include_bytes!("../../tests/fixtures/self_signed_cert.der").to_vec(),
    );
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
        include_bytes!("../../tests/fixtures/self_signed_key.der")
            .to_vec()
            .into(),
    );
    let server = std::sync::Arc::new(
        rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap(),
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            if let Ok(mut conn) = rustls::ServerConnection::new(server.clone()) {
                let _ = conn.complete_io(&mut stream);
            }
        }
    });
    port
}

#[tokio::test]
async fn untrusted_api_server_certificate_maps_to_tls_with_its_reason() {
    let port = spawn_untrusted_api_server();
    let config = kube::Config::new(format!("https://localhost:{port}").parse().unwrap());
    let client = kube::Client::try_from(config).unwrap();
    let err = client.apiserver_version().await.unwrap_err();
    let mapped = map_error(err, "list pipelineruns");
    let PluginError::Tls(message) = mapped else {
        panic!("expected a TLS error, got {mapped:?}");
    };
    assert!(message.starts_with("list pipelineruns: "), "{message}");
    assert!(message.contains("certificate"), "{message}");
}
