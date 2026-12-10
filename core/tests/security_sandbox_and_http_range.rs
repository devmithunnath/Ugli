use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread,
};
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
    for (host, auth, path, status) in [
        ("localhost", "", "/mcp", 401),
        ("example.invalid", token, "/mcp", 403),
        ("localhost", token, "/unknown", 404),
        ("localhost", token, "/mcp", 200),
    ] {
        let mut stream = TcpStream::connect(addr).unwrap();
        write!(stream,"POST {path} HTTP/1.1\r\nHost: {host}:{}\r\nAuthorization: Bearer {auth}\r\nContent-Length: {}\r\n\r\n{body}",addr.port(),body.len()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{response}"
        );
    }
}
