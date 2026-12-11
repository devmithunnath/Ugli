use std::{net::TcpListener, thread};
use ugli_core::agent_server::{
    McpProfile, serve_http_on_listener_with_profile, serve_http_with_profile,
};

#[test]
fn loopback_rpc_requires_authorized_local_requests() {
    let token = "local-test-secret";
    assert!(serve_http_with_profile("0.0.0.0:0", token, McpProfile::Full).is_err());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        serve_http_on_listener_with_profile(listener, token, McpProfile::Full).unwrap()
    });
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap();
    for (host, auth, path, status) in [
        ("localhost", "", "/mcp", 401),
        ("example.invalid", token, "/mcp", 403),
        ("localhost", token, "/unknown", 404),
        ("localhost", token, "/mcp", 200),
    ] {
        let response = client
            .post(format!("http://{addr}{path}"))
            .header(reqwest::header::HOST, format!("{host}:{}", addr.port()))
            .bearer_auth(auth)
            .body(body)
            .send()
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
        let payload: serde_json::Value = response.json().unwrap();
        if status == 200 {
            assert_eq!(payload["id"], 1);
        } else {
            assert!(payload["error"].is_string(), "{payload}");
        }
    }
}
