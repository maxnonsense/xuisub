use std::ops::ControlFlow;

use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{any, body_json, header, method, path},
};
use xuisub::{
    AddPlan, BulkOutcome, BulkPlan, BulkRequest, BulkResult, BulkState, Client, Config, Error,
    Manager, NewClient, NewClients, NewPerson, NewSubscription,
};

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
    // Not from the pool of `MockServer::start`, whose servers keep listening when dropped.
    let server = MockServer::builder().start().await;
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

fn link(group: &str) -> NewSubscription {
    NewSubscription {
        server: "a".into(),
        email: "old".into(),
        group: group.into(),
    }
}

/// "old" exists on a, but not on b and main.
async fn setup_link() -> Setup {
    let s = setup().await;
    deletable(&s.a, "old", "sub1").await;
    for server in [&s.main, &s.b] {
        on(server, "GET", "/clients/list", ok(Value::Null)).await;
        on(server, "POST", "/clients/add", ok(Value::Null)).await;
    }
    s
}

#[tokio::test]
async fn link_keeps_identity_and_creates_only_where_missing() {
    let s = setup_link().await;
    let plan = s.manager.plan_subscription(link("both")).await.unwrap();
    assert_eq!(
        (&*plan.email, &*plan.sub_id, &*plan.client.name),
        ("old", "sub1", "Alex K")
    );
    assert_eq!(plan.existing, ["a"]);
    let links = json!({ "externalLinks": [
        { "kind": "subscription", "value": "http://a.test/sub/sub1", "remark": "a" },
        { "kind": "subscription", "value": "http://b.test/sub/sub1", "remark": "b" },
    ]});
    Mock::given(path(format!("{API}/clients/old/externalLinks")))
        .and(body_json(&links))
        .respond_with(ok(Value::Null))
        .expect(1)
        .mount(&s.main)
        .await;
    let report = s.manager.add_client(&plan).await.unwrap();
    assert_eq!(report.subscription_url, "http://main.test/sub/sub1");
    assert!(writes(&s.a).await.is_empty());
    assert_eq!(writes(&s.b).await, ["/clients/add"]);
}

#[tokio::test]
async fn link_rollback_never_touches_the_existing_client() {
    let s = setup_link().await;
    let plan = s.manager.plan_subscription(link("both")).await.unwrap();
    let route = "/clients/old/externalLinks";
    on(&s.main, "POST", route, refused("bad link")).await;
    let error = s.manager.add_client(&plan).await.unwrap_err();
    assert!(matches!(error, Error::AddFailed { .. }), "{error}");
    assert!(writes(&s.a).await.is_empty());
}

#[tokio::test]
async fn link_refuses_stale_plan() {
    let s = setup_link().await;
    let plan = s.manager.plan_subscription(link("both")).await.unwrap();
    // Someone creates the client on b before the plan is confirmed.
    s.b.reset().await;
    let options = json!([{ "id": 1, "protocol": "vless" }]);
    on(&s.b, "GET", "/inbounds/options", ok(options)).await;
    let settings = json!({ "subEnable": true, "subURI": "http://b.test/sub/" });
    on(&s.b, "POST", "/setting/defaultSettings", ok(settings)).await;
    deletable(&s.b, "old", "sub1").await;
    let error = s.manager.add_client(&plan).await.unwrap_err();
    assert!(error.to_string().contains("changed"), "{error}");
    for server in [&s.main, &s.a, &s.b] {
        assert!(writes(server).await.is_empty());
    }
}

#[tokio::test]
async fn link_reports_conflicts() {
    let s = setup().await;
    deletable(&s.a, "old", "sub1").await;
    on(
        &s.main,
        "GET",
        "/clients/list",
        ok(json!([row("old", "sub1")])),
    )
    .await;
    let others = json!([row("OLD", "sub2"), row("new", "sub1")]);
    on(&s.b, "GET", "/clients/list", ok(others)).await;
    let error = s.manager.plan_subscription(link("both")).await.unwrap_err();
    let Error::Conflict(conflicts) = error else {
        panic!("{error}")
    };
    assert_eq!(names(&conflicts), ["main", "b", "b"]);
    assert!(conflicts[0].reason.contains("already has a subscription"));
    assert!(conflicts[1].reason.contains("different subscription ID"));
    assert!(conflicts[2].reason.contains("used by new"));
}

#[tokio::test]
async fn link_validates_input() {
    let s = setup().await;
    deletable(&s.a, "old", "").await;
    let error = |request| async { s.manager.plan_subscription(request).await.unwrap_err() };
    let from_b = NewSubscription {
        server: "b".into(),
        ..link("only-a")
    };
    assert!(error(from_b).await.to_string().contains("not in group"));
    let unknown = NewSubscription {
        email: "nobody".into(),
        ..link("both")
    };
    assert!(error(unknown).await.to_string().contains("no client"));
    assert!(
        error(link("both"))
            .await
            .to_string()
            .contains("no subscription ID")
    );
}

/// Server a has c1 to c4. c2 is on main already, c3 conflicts on b.
async fn setup_bulk() -> Setup {
    let s = setup().await;
    let all = ["c1", "c2", "c3", "c4"].map(|c| row(c, &format!("sub-{c}")));
    on(&s.a, "GET", "/clients/list", ok(json!(all))).await;
    on(
        &s.main,
        "GET",
        "/clients/list",
        ok(json!([row("c2", "sub-c2")])),
    )
    .await;
    on(
        &s.b,
        "GET",
        "/clients/list",
        ok(json!([row("c3", "other")])),
    )
    .await;
    s
}

fn bulk(emails: &[&str]) -> BulkRequest {
    BulkRequest {
        server: "a".into(),
        emails: emails.iter().map(|e| (*e).to_owned()).collect(),
        group: "both".into(),
    }
}

async fn run(s: &Setup, plan: &BulkPlan) -> Vec<BulkResult> {
    let proceed = |_: xuisub::BulkProgress<'_>| ControlFlow::Continue(());
    s.manager.add_subscriptions(plan, proceed).await.unwrap()
}

fn created(client: &str) -> BulkOutcome {
    BulkOutcome::Created {
        url: format!("http://main.test/sub/sub-{client}"),
    }
}

async fn accept_creation(s: &Setup, clients: &[&str]) {
    for server in [&s.main, &s.b] {
        on(server, "POST", "/clients/add", ok(Value::Null)).await;
    }
    for client in clients {
        let links = format!("/clients/{client}/externalLinks");
        on(&s.main, "POST", &links, ok(Value::Null)).await;
    }
}

#[tokio::test]
async fn bulk_handles_each_client_on_its_own() {
    let s = setup_bulk().await;
    accept_creation(&s, &["c1", "c4"]).await;
    let request = bulk(&["c1", "c2", "c3", "c4", "gone", "c1"]);
    let plan = s.manager.plan_subscriptions(request).await.unwrap();
    let states: Vec<_> = plan.items.iter().map(|i| (&*i.email, &i.state)).collect();
    assert!(matches!(
        states[..],
        [
            ("c1", BulkState::Ready(_)),
            ("c2", BulkState::OnMain { .. }),
            ("c3", BulkState::Blocked { .. }),
            ("c4", BulkState::Ready(_)),
            ("gone", BulkState::Blocked { .. }),
        ]
    ));

    let mut progress = Vec::new();
    let results = s
        .manager
        .add_subscriptions(&plan, |p| {
            progress.push((p.number, p.total, p.email.to_owned()));
            ControlFlow::Continue(())
        })
        .await
        .unwrap();
    assert_eq!(progress, [(1, 2, "c1".into()), (2, 2, "c4".into())]);
    assert_eq!(results[0].outcome, created("c1"));
    let url = "http://main.test/sub/sub-c2".to_owned();
    assert_eq!(results[1].outcome, BulkOutcome::Existing { url });
    assert!(
        matches!(&results[2].outcome, BulkOutcome::Failed { reason } if reason.contains("b: c3"))
    );
    assert_eq!(results[3].outcome, created("c4"));

    assert!(writes(&s.a).await.is_empty());
    assert_eq!(writes(&s.b).await, ["/clients/add", "/clients/add"]);
    // One client list per panel for planning and one for the run.
    for server in [&s.main, &s.a, &s.b] {
        let requests = server.received_requests().await.unwrap();
        let lists = requests
            .iter()
            .filter(|r| r.url.path().ends_with("/clients/list"));
        assert_eq!(lists.count(), 2);
    }
}

#[tokio::test]
async fn bulk_shows_existing_links_without_pool_servers() {
    let s = setup_bulk().await;
    let plan = s.manager.plan_subscriptions(bulk(&["c2"])).await.unwrap();
    s.b.reset().await;
    let results = run(&s, &plan).await;
    assert_eq!(
        results[0].outcome.url(),
        Some("http://main.test/sub/sub-c2")
    );
    assert!(writes(&s.main).await.is_empty());
}

#[tokio::test]
async fn bulk_continues_after_a_rolled_back_client() {
    let s = setup_bulk().await;
    accept_creation(&s, &["c4"]).await;
    let bad = "/clients/c1/externalLinks";
    on(&s.main, "POST", bad, refused("bad link")).await;
    let plan = s
        .manager
        .plan_subscriptions(bulk(&["c1", "c4"]))
        .await
        .unwrap();
    let results = run(&s, &plan).await;
    assert!(
        matches!(&results[0].outcome, BulkOutcome::Failed { reason } if reason.contains("bad link"))
    );
    assert_eq!(results[1].outcome, created("c4"));
    assert!(writes(&s.a).await.is_empty());
}

#[tokio::test]
async fn bulk_stops_when_a_server_goes_down() {
    let s = setup_bulk().await;
    accept_creation(&s, &["c1", "c4"]).await;
    let plan = s
        .manager
        .plan_subscriptions(bulk(&["c1", "c2", "c4"]))
        .await
        .unwrap();
    let mut b = Some(s.b);
    let results = s
        .manager
        .add_subscriptions(&plan, |_| {
            drop(b.take()); // connections are refused from now on
            ControlFlow::Continue(())
        })
        .await
        .unwrap();
    let BulkOutcome::Failed { reason } = &results[0].outcome else {
        panic!("{results:?}")
    };
    assert!(reason.contains("unreachable"), "{reason}");
    assert!(matches!(results[1].outcome, BulkOutcome::Existing { .. }));
    assert_eq!(results[2].outcome, BulkOutcome::NotAttempted);
    assert!(writes(&s.main).await.is_empty());
}

#[tokio::test]
async fn bulk_can_be_stopped() {
    let s = setup_bulk().await;
    accept_creation(&s, &["c1", "c4"]).await;
    let plan = s
        .manager
        .plan_subscriptions(bulk(&["c1", "c4"]))
        .await
        .unwrap();
    let stop_at_second = |p: xuisub::BulkProgress<'_>| match p.number {
        1 => ControlFlow::Continue(()),
        _ => ControlFlow::Break(()),
    };
    let results = s
        .manager
        .add_subscriptions(&plan, stop_at_second)
        .await
        .unwrap();
    assert_eq!(results[0].outcome, created("c1"));
    assert_eq!(results[1].outcome, BulkOutcome::NotAttempted);
    assert_eq!(writes(&s.b).await, ["/clients/add"]);
}

#[tokio::test]
async fn bulk_skips_clients_that_changed_since_the_plan() {
    let s = setup_bulk().await;
    accept_creation(&s, &["c1", "c4"]).await;
    let mut plan = s
        .manager
        .plan_subscriptions(bulk(&["c1", "c4"]))
        .await
        .unwrap();
    // As if c1 had been on b when the plan was made.
    let BulkState::Ready(add) = &mut plan.items[0].state else {
        panic!("{plan:?}")
    };
    add.existing.push("b".into());
    let results = run(&s, &plan).await;
    assert!(
        matches!(&results[0].outcome, BulkOutcome::Failed { reason } if reason.contains("changed"))
    );
    assert_eq!(results[1].outcome, created("c4"));
    assert_eq!(writes(&s.b).await, ["/clients/add"]);
}

#[tokio::test]
async fn bulk_plan_needs_all_servers() {
    let s = setup_bulk().await;
    s.b.reset().await;
    let error = s
        .manager
        .plan_subscriptions(bulk(&["c1"]))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Unavailable(f) if names(f) == ["b"]),
        "{error}"
    );
}

#[tokio::test]
async fn bulk_creates_new_clients() {
    let s = setup().await;
    let person = |tag: &str, name: &str| NewPerson {
        tag: tag.into(),
        name: name.into(),
    };
    let request = |clients| NewClients {
        group: "both".into(),
        clients,
    };
    let plan = |clients| s.manager.plan_clients(request(clients));
    assert!(plan(vec![]).is_err());
    let error = plan(vec![person("ok", ""), person("a/b", "")]).unwrap_err();
    assert!(error.to_string().contains("client 2 (\"a/b\")"), "{error}");

    let plan = plan(vec![
        person("ann", "Ann A"),
        person("ann", ""),
        person("bob", ""),
    ])
    .unwrap();
    for server in [&s.main, &s.a, &s.b] {
        on(server, "GET", "/clients/list", ok(Value::Null)).await;
        on(server, "POST", "/clients/add", ok(Value::Null)).await;
    }
    // The second one can't be linked and is rolled back.
    for (item, response) in
        plan.items
            .iter()
            .zip([ok(Value::Null), refused("bad"), ok(Value::Null)])
    {
        let links = format!("/clients/{}/externalLinks", item.email);
        on(&s.main, "POST", &links, response).await;
    }
    let results = run(&s, &plan).await;
    let has_link: Vec<_> = results.iter().map(|r| r.outcome.url().is_some()).collect();
    assert_eq!(has_link, [true, false, true]);
    assert!(results[0].email.starts_with("ann-") && results[0].email != results[1].email);
    for server in [&s.a, &s.b] {
        assert_eq!(writes(server).await, ["/clients/add"; 3]);
    }
}

#[tokio::test]
async fn subscriptions_are_listed_from_main_alone() {
    let s = setup().await;
    let rows = json!([row("alex-1", "s1"), row("no-sub", "")]);
    on(&s.main, "GET", "/clients/list", ok(rows)).await;
    let list = s.manager.list_subscriptions().await.unwrap();
    let links: Vec<_> = list
        .iter()
        .map(|s| (&*s.client.email, s.url.as_deref()))
        .collect();
    assert_eq!(
        links,
        [
            ("alex-1", Some("http://main.test/sub/s1")),
            ("no-sub", None)
        ]
    );
    assert!(writes(&s.main).await.is_empty());
    for server in [&s.a, &s.b] {
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}
