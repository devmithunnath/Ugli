use serde_json::{Value, json};
use ugli_core::agent_server::{
    McpProfile, McpServerHooks, OpenSourceHooks, handle_jsonrpc_with_hooks,
};

struct TestHost;

impl McpServerHooks for TestHost {
    fn extra_tools(&self, _: McpProfile) -> Vec<Value> {
        vec![
            json!({"name":"host_echo","description":"Return a test message","inputSchema":{"type":"object"}}),
        ]
    }
    fn check_entitlement(&self, operation: &str) -> Result<(), Value> {
        if operation == "host_blocked" {
            Err(json!({"code":-32001,"message":"Host denied this call"}))
        } else {
            Ok(())
        }
    }
    fn call_extra_tool(&self, name: &str, args: &Value) -> Option<Result<Value, String>> {
        (name == "host_echo").then(|| Ok(json!({"content":[{"type":"text","text":args["text"]}]})))
    }
    fn extra_resources(&self) -> Vec<Value> {
        vec![json!({"uri":"host://guide","name":"Guide","mimeType":"text/plain"})]
    }
    fn read_extra_resource(&self, uri: &str) -> Option<Value> {
        (uri == "host://guide").then(|| json!({"contents":[{"uri":uri,"text":"guide"}]}))
    }
}

#[test]
fn hosts_extend_discovery_dispatch_and_access_checks() {
    let request = |host: &dyn McpServerHooks, method: &str, params: Value| {
        handle_jsonrpc_with_hooks(
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
            McpProfile::Lite,
            host,
        )
        .unwrap()
    };
    let base = request(&OpenSourceHooks, "tools/list", json!({}));
    assert_eq!(base["result"]["tools"].as_array().unwrap().len(), 15);
    let list = request(&TestHost, "tools/list", json!({}));
    assert_eq!(
        list["result"]["tools"].as_array().unwrap().last().unwrap()["name"],
        "host_echo"
    );
    let echo = request(
        &TestHost,
        "tools/call",
        json!({"name":"host_echo","arguments":{"text":"hello"}}),
    );
    assert_eq!(echo["result"]["content"][0]["text"], "hello");
    let blocked = request(
        &TestHost,
        "tools/call",
        json!({"name":"host_blocked","arguments":{}}),
    );
    assert_eq!(blocked["error"]["code"], -32001);
    let resources = request(&TestHost, "resources/list", json!({}));
    assert!(
        resources["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["uri"] == "host://guide")
    );
    let guide = request(&TestHost, "resources/read", json!({"uri":"host://guide"}));
    assert_eq!(guide["result"]["contents"][0]["text"], "guide");
}
