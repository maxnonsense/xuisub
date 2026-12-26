use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{any, body_json, header, method, path},
};
use xuisub::{AddPlan, Client, Config, Error, Manager, NewClient};

const API: &str = "/base/panel/api";

fn ok(obj: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "success": true, "msg": "", "obj": obj }))
}

fn refused(msg: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "success": false, "msg": msg, "obj": null }))
}

async fn on(server: &MockServer, verb: &str, route: &str, response: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(format!("{API}{route}")))
        .and(header("Authorization", "Bearer secret"))
        .respond_with(response)
        .mount(server)
        .await;
}

/// A healthy panel whose subscriptions are at http://<name>.test/sub/.
async fn panel(name: &str) -> MockServer {
    let server = MockServer::start().await;
    let inbounds = json!([
        { "id": 1, "protocol": "vless", "tlsFlowCapable": true },
        { "id": 2, "protocol": "mixed" },
        { "id": 3, "protocol": "trojan", "tlsFlowCapable": false },
    ]);
    on(&server, "GET", "/inbounds/options", ok(inbounds)).await;
    let settings = json!({ "subEnable": true, "subURI": format!("http://{name}.test/sub/") });
    on(&server, "POST", "/setting/defaultSettings", ok(settings)).await;
    server
}

struct Setup {
    main: MockServer,
    a: MockServer,
    b: MockServer,
    manager: Manager,
}

async fn setup() -> Setup {
    let (main, a, b) = (panel("main").await, panel("a").await, panel("b").await);
    let config = format!(
        "main: {{ url: '{}/base/', token: secret }}
servers:
  a: {{ url: '{}/base', token: secret }}
  b: {{ url: '{}/base', token: secret }}
groups:
  both: [a, b]
  only-a: [a]",
        main.uri(),
        a.uri(),
        b.uri()
    );
    let manager = Manager::new(Config::parse(&config).unwrap()).unwrap();
    Setup {
        main,
        a,
        b,
        manager,
    }
}

impl Setup {
    fn plan(&self, group: &str) -> AddPlan {
        self.manager
            .plan_add(NewClient {
                group: group.into(),
                tag: "alex".into(),
                name: "Alex K".into(),
            })
            .unwrap()
    }
}

/// Every request except the read-only ones, as "path".
async fn writes(server: &MockServer) -> Vec<String> {
    let requests = server.received_requests().await.unwrap();
    requests
        .iter()
        .filter(|r| r.method.as_str() == "POST" && !r.url.path().ends_with("defaultSettings"))
        .map(|r| r.url.path().trim_start_matches(API).to_owned())
        .collect()
}

fn row(email: &str, sub_id: &str) -> Value {
    json!({ "email": email, "subId": sub_id, "comment": "Alex K", "enable": true })
}

/// Makes the panel accept deletion of the planned client.
async fn deletable(server: &MockServer, email: &str, sub_id: &str) {
    on(
        server,
        "GET",
        "/clients/list",
        ok(json!([row(email, sub_id)])),
    )
    .await;
    on(
        server,
        "POST",
        &format!("/clients/del/{email}"),
        ok(Value::Null),
    )
    .await;
}

fn client(email: &str, sub_id: &str) -> Client {
    serde_json::from_value(row(email, sub_id)).unwrap()
}

fn names(failures: &[xuisub::ServerFailure]) -> Vec<&str> {
    failures.iter().map(|f| f.server.as_str()).collect()
}

#[tokio::test]
async fn add_creates_everywhere_and_links_on_main() {
    let s = setup().await;
    let plan = s.plan("both");
    let create = json!({
        "client": {
            "email": plan.email, "subId": plan.sub_id, "comment": "Alex K",
            "enable": true, "flow": "xtls-rprx-vision",
        },
        "inboundIds": [1, 3],
    });
    for server in [&s.main, &s.a, &s.b] {
        Mock::given(path(format!("{API}/clients/add")))
            .and(body_json(&create))
            .respond_with(ok(Value::Null))
            .expect(1)
            .mount(server)
            .await;
    }
    let links = json!({ "externalLinks": [
        { "kind": "subscription", "value": format!("http://a.test/sub/{}", plan.sub_id), "remark": "a" },
        { "kind": "subscription", "value": format!("http://b.test/sub/{}", plan.sub_id), "remark": "b" },
    ]});
    Mock::given(path(format!("{API}/clients/{}/externalLinks", plan.email)))
        .and(body_json(&links))
        .respond_with(ok(Value::Null))
        .expect(1)
        .mount(&s.main)
        .await;

    let report = s.manager.add_client(&plan).await.unwrap();
    assert_eq!(
        report.subscription_url,
        format!("http://main.test/sub/{}", plan.sub_id)
    );
    assert_eq!(report.servers, ["a", "b"]);
}

#[tokio::test]
async fn add_only_touches_the_group() {
    let s = setup().await;
    let plan = s.plan("only-a");
    on(&s.a, "POST", "/clients/add", ok(Value::Null)).await;
    on(&s.main, "POST", "/clients/add", ok(Value::Null)).await;
    let links = format!("/clients/{}/externalLinks", plan.email);
    on(&s.main, "POST", &links, ok(Value::Null)).await;
    s.manager.add_client(&plan).await.unwrap();
    assert!(s.b.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn failed_preflight_writes_nothing() {
    let s = setup().await;
    s.b.reset().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(401))
        .mount(&s.b)
        .await;
    let error = s.manager.add_client(&s.plan("both")).await.unwrap_err();
    let Error::Unavailable(failures) = error else {
        panic!("{error}")
    };
    assert_eq!(names(&failures), ["b"]);
    assert!(failures[0].reason.contains("token rejected"));
    for server in [&s.main, &s.a, &s.b] {
        assert!(writes(server).await.is_empty());
    }
}

#[tokio::test]
async fn pool_failure_rolls_back_all_attempted_servers() {
    let s = setup().await;
    let plan = s.plan("both");
    on(&s.a, "POST", "/clients/add", ok(Value::Null)).await;
    on(&s.b, "POST", "/clients/add", refused("inbound 3: boom")).await;
    for server in [&s.a, &s.b] {
        deletable(server, &plan.email, &plan.sub_id).await;
    }
    let error = s.manager.add_client(&plan).await.unwrap_err();
    let Error::AddFailed {
        causes,
        not_cleaned,
    } = error
    else {
        panic!("{error}")
    };
    assert_eq!(names(&causes), ["b"]);
    assert!(causes[0].reason.contains("inbound 3: boom"));
    assert!(not_cleaned.is_empty());
    let delete = format!("/clients/del/{}", plan.email);
    assert_eq!(writes(&s.a).await, ["/clients/add", &delete]);
    assert_eq!(writes(&s.b).await, ["/clients/add", &delete]);
    assert!(writes(&s.main).await.is_empty());
}

#[tokio::test]
async fn main_failure_rolls_back_and_reports_leftovers() {
    let s = setup().await;
    let plan = s.plan("both");
    for server in [&s.a, &s.b] {
        on(server, "POST", "/clients/add", ok(Value::Null)).await;
    }
    on(&s.main, "POST", "/clients/add", refused("no")).await;
    on(&s.main, "GET", "/clients/list", ok(Value::Null)).await;
    deletable(&s.a, &plan.email, &plan.sub_id).await;
    on(&s.b, "GET", "/clients/list", ResponseTemplate::new(500)).await;
    let error = s.manager.add_client(&plan).await.unwrap_err();
    let Error::AddFailed {
        causes,
        not_cleaned,
    } = error
    else {
        panic!("{error}")
    };
    assert_eq!(names(&causes), ["main"]);
    assert_eq!(names(&not_cleaned), ["b"]);
    assert_eq!(writes(&s.main).await, ["/clients/add"]);
}

#[tokio::test]
async fn external_link_failure_rolls_back_main_too() {
    let s = setup().await;
    let plan = s.plan("both");
    for server in [&s.main, &s.a, &s.b] {
        on(server, "POST", "/clients/add", ok(Value::Null)).await;
        deletable(server, &plan.email, &plan.sub_id).await;
    }
    let links = format!("/clients/{}/externalLinks", plan.email);
    on(&s.main, "POST", &links, refused("bad link")).await;
    let error = s.manager.add_client(&plan).await.unwrap_err();
    assert!(matches!(&error, Error::AddFailed { not_cleaned, .. } if not_cleaned.is_empty()));
    let delete = format!("/clients/del/{}", plan.email);
    for server in [&s.main, &s.a, &s.b] {
        assert!(writes(server).await.contains(&delete));
    }
}

#[tokio::test]
async fn delete_requires_matching_sub_id() {
    let s = setup().await;
    deletable(&s.main, "alex-1", "sub1").await;
    deletable(&s.a, "alex-1", "sub1").await;
    deletable(&s.b, "alex-1", "someone-else").await;
    let report = s.manager.delete_client(&client("alex-1", "sub1")).await;
    assert_eq!(report.deleted_from, ["a", "main"]);
    assert_eq!(report.not_found, ["b"]);
    assert!(report.failures.is_empty());
    assert!(writes(&s.b).await.is_empty());
}

#[tokio::test]
async fn delete_without_sub_id_leaves_servers_alone() {
    let s = setup().await;
    for server in [&s.main, &s.a, &s.b] {
        deletable(server, "alex-1", "").await;
    }
    let report = s.manager.delete_client(&client("alex-1", "")).await;
    assert_eq!(report.deleted_from, ["main"]);
    assert_eq!(report.not_found, ["a", "b"]);
}

#[tokio::test]
async fn delete_keeps_main_if_a_server_fails() {
    let s = setup().await;
    deletable(&s.main, "alex-1", "sub1").await;
    deletable(&s.a, "alex-1", "sub1").await;
    on(&s.b, "GET", "/clients/list", ResponseTemplate::new(502)).await;
    let report = s.manager.delete_client(&client("alex-1", "sub1")).await;
    assert_eq!(report.deleted_from, ["a"]);
    assert_eq!(names(&report.failures), ["b"]);
    assert!(writes(&s.main).await.is_empty());
}

#[tokio::test]
async fn emails_are_escaped_in_paths() {
    let s = setup().await;
    let odd = "ал?ex#1%";
    on(
        &s.main,
        "GET",
        "/clients/list",
        ok(json!([row(odd, "sub1")])),
    )
    .await;
    for server in [&s.a, &s.b] {
        on(server, "GET", "/clients/list", ok(json!([]))).await;
    }
    let route = "/clients/del/%D0%B0%D0%BB%3Fex%231%25";
    on(&s.main, "POST", route, ok(Value::Null)).await;
    let report = s.manager.delete_client(&client(odd, "sub1")).await;
    assert_eq!(report.deleted_from, ["main"], "{:?}", report.failures);
}

#[tokio::test]
async fn check_reports_each_problem() {
    let s = setup().await;
    s.a.reset().await;
    on(
        &s.a,
        "GET",
        "/inbounds/options",
        ok(json!([{ "id": 1, "protocol": "vless" }])),
    )
    .await;
    let settings = json!({ "subEnable": false });
    on(&s.a, "POST", "/setting/defaultSettings", ok(settings)).await;
    s.b.reset().await; // answers 404
    let statuses = s.manager.check_servers().await;
    assert_eq!(statuses[0].name, "main");
    assert_eq!(statuses[0].problem, None);
    assert!(
        statuses[1]
            .problem
            .as_ref()
            .unwrap()
            .contains("subscriptions are disabled")
    );
    assert!(statuses[2].problem.as_ref().unwrap().contains("404"));
}

#[tokio::test]
async fn plan_validates_input() {
    let s = setup().await;
    let plan = |group: &str, tag: &str| {
        s.manager.plan_add(NewClient {
            group: group.into(),
            tag: tag.into(),
            name: String::new(),
        })
    };
    for tag in ["", "  ", "a b", "a/b", "a\\b"] {
        assert!(
            matches!(plan("both", tag), Err(Error::InvalidInput(_))),
            "{tag:?}"
        );
    }
    assert!(plan("nope", "alex").is_err());
    let (one, two) = (
        plan("both", " alex ").unwrap(),
        plan("both", "alex").unwrap(),
    );
    assert!(one.email.starts_with("alex-") && one.email.len() == 11);
    assert_eq!(one.sub_id.len(), 16);
    assert!(one.email != two.email && one.sub_id != two.sub_id);
}
