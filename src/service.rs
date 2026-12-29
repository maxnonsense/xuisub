use std::{ops::ControlFlow, time::Duration};

use futures_util::future::join_all;
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};

use crate::{
    config::Config,
    error::{Error, PanelError, Result, ServerFailure},
    xui::{Client, ExternalSubscription, PanelInfo, XuiClient},
};

/// Name under which the main panel appears in reports.
pub const MAIN: &str = "main";

const EMAIL_SUFFIX_LEN: usize = 6;
const SUB_ID_LEN: usize = 16;
/// Time given to a request that broke off before looking for what it left behind.
const SETTLE_DELAY: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewClient {
    pub group: String,
    /// Email prefix.
    pub tag: String,
    /// Stored as the client's comment.
    pub name: String,
}

/// Several clients to create in one group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewClients {
    pub group: String,
    pub clients: Vec<NewPerson>,
}

/// Tag and name as in [`NewClient`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewPerson {
    pub tag: String,
    #[serde(default)]
    pub name: String,
}

/// A subscription for a client that so far exists only on a pool server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewSubscription {
    pub server: String,
    pub email: String,
    /// Must contain `server`.
    pub group: String,
}

/// A validated addition with its generated identity, ready to be confirmed.
#[derive(Debug, Clone, Serialize)]
pub struct AddPlan {
    pub client: NewClient,
    pub email: String,
    pub sub_id: String,
    pub servers: Vec<String>,
    /// Those of `servers` that already have this client. It is linked there as it
    /// is, and never touched by a rollback.
    pub existing: Vec<String>,
}

/// Like [`NewSubscription`] for several clients of one server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkRequest {
    pub server: String,
    pub emails: Vec<String>,
    /// Must contain `server`.
    pub group: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BulkPlan {
    pub group: String,
    pub servers: Vec<String>,
    pub items: Vec<BulkItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BulkItem {
    pub email: String,
    pub name: String,
    pub state: BulkState,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BulkState {
    Ready(AddPlan),
    /// The client already has a subscription on main, which is left as it is.
    OnMain {
        sub_id: String,
    },
    Blocked {
        reason: String,
    },
}

/// The client about to be created.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct BulkProgress<'a> {
    /// Starts at 1.
    pub number: usize,
    pub total: usize,
    pub email: &'a str,
}

#[derive(Debug, Clone, Serialize)]
pub struct BulkResult {
    pub email: String,
    pub name: String,
    pub outcome: BulkOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BulkOutcome {
    Created {
        url: String,
    },
    /// The subscription was there before.
    Existing {
        url: String,
    },
    Failed {
        reason: String,
    },
    /// The run was stopped before this client.
    NotAttempted,
}

impl BulkOutcome {
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Created { url } | Self::Existing { url } => Some(url),
            Self::Failed { .. } | Self::NotAttempted => None,
        }
    }
}

/// A client of the main panel with its subscription link.
#[derive(Debug, Clone, Serialize)]
pub struct Subscription {
    pub client: Client,
    /// `None` if the client has no subscription ID.
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AddReport {
    pub email: String,
    pub subscription_url: String,
    pub servers: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeleteReport {
    pub email: String,
    pub deleted_from: Vec<String>,
    /// Servers that had no such client.
    pub not_found: Vec<String>,
    /// If not empty, the client was kept on the main panel so that the deletion
    /// can be repeated.
    pub failures: Vec<ServerFailure>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerStatus {
    pub name: String,
    /// `None` if the server is usable.
    pub problem: Option<String>,
}

pub struct Manager {
    main: XuiClient,
    servers: IndexMap<String, XuiClient>,
    groups: IndexMap<String, Vec<String>>,
}

impl Manager {
    pub fn new(config: Config) -> Result<Self> {
        let connect = |name: &str, panel| XuiClient::new(panel).map_err(|e| server_error(name, e));
        let main = connect(MAIN, config.main)?;
        let servers = config
            .servers
            .into_iter()
            .map(|(name, panel)| connect(&name, panel).map(|client| (name, client)))
            .collect::<Result<_>>()?;
        Ok(Self {
            main,
            servers,
            groups: config.groups,
        })
    }

    pub fn server_names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.servers.keys().map(String::as_str)
    }

    /// Group names with their servers, in config order.
    pub fn groups(&self) -> &IndexMap<String, Vec<String>> {
        &self.groups
    }

    /// Checks the main panel and all servers. The main panel comes first.
    pub async fn check_servers(&self) -> Vec<ServerStatus> {
        join_all(self.panels().map(|(name, panel)| async move {
            ServerStatus {
                name: name.to_owned(),
                problem: panel.probe().await.err().map(|e| e.to_string()),
            }
        }))
        .await
    }

    /// Clients of the main panel.
    pub async fn list_clients(&self) -> Result<Vec<Client>> {
        self.main.clients().await.map_err(|e| server_error(MAIN, e))
    }

    /// Clients of the main panel with their subscription links. Only reads, and
    /// doesn't need the pool servers.
    pub async fn list_subscriptions(&self) -> Result<Vec<Subscription>> {
        let (info, clients) = futures_util::try_join!(self.main.probe(), self.main.clients())
            .map_err(|e| server_error(MAIN, e))?;
        let subscriptions = clients.into_iter().map(|client| Subscription {
            url: (!client.sub_id.is_empty()).then(|| info.subscription_url(&client.sub_id)),
            client,
        });
        Ok(subscriptions.collect())
    }

    /// Clients of a pool server.
    pub async fn list_server_clients(&self, server: &str) -> Result<Vec<Client>> {
        let clients = self.server(server)?.clients().await;
        clients.map_err(|e| server_error(server, e))
    }

    /// Plans a main panel subscription for an existing client of a pool server,
    /// keeping its email, subscription ID and name. Servers of the group that lack
    /// the client will get it. Only reads.
    pub async fn plan_subscription(&self, request: NewSubscription) -> Result<AddPlan> {
        let NewSubscription {
            server,
            email,
            group,
        } = request;
        let servers = self.group_with(&group, &server)?;
        let clients = self.list_server_clients(&server).await?;
        let client = clients
            .into_iter()
            .find(|c| c.email == email)
            .ok_or_else(|| Error::InvalidInput(format!("{server} has no client {email:?}")))?;
        if client.sub_id.is_empty() {
            return Err(Error::InvalidInput(format!(
                "{email} has no subscription ID on {server}"
            )));
        }
        let existing = self.find_existing(servers, &email, &client.sub_id).await?;
        Ok(link_plan(&group, servers, client, existing))
    }

    /// Like [`Self::plan_add`] for several clients, to be created by
    /// [`Self::add_subscriptions`]. Items keep the order of the request.
    pub fn plan_clients(&self, request: NewClients) -> Result<BulkPlan> {
        let NewClients { group, clients } = request;
        let servers = self.group(&group)?.clone();
        if clients.is_empty() {
            return Err(Error::InvalidInput("no clients entered".into()));
        }
        let items = clients
            .into_iter()
            .enumerate()
            .map(|(i, NewPerson { tag, name })| {
                let problem = format!("client {} ({tag:?})", i + 1);
                let plan = self
                    .plan_add(NewClient {
                        group: group.clone(),
                        tag,
                        name,
                    })
                    .map_err(|e| Error::InvalidInput(format!("{problem}: {e}")))?;
                Ok(BulkItem {
                    email: plan.email.clone(),
                    name: plan.client.name.clone(),
                    state: BulkState::Ready(plan),
                })
            })
            .collect::<Result<_>>()?;
        Ok(BulkPlan {
            group,
            servers,
            items,
        })
    }

    /// Plans subscriptions for several clients of a server. A problem with one
    /// client only blocks that client. Only reads.
    pub async fn plan_subscriptions(&self, request: BulkRequest) -> Result<BulkPlan> {
        let BulkRequest {
            server,
            emails,
            group,
        } = request;
        let servers = self.group_with(&group, &server)?;
        let snapshot = self.snapshot(servers).await?;
        let emails: IndexSet<_> = emails.into_iter().collect();
        let items = emails
            .into_iter()
            .map(|email| {
                let Some(client) = snapshot.client(&server, &email) else {
                    return BulkItem {
                        state: BulkState::Blocked {
                            reason: format!("not found on {server}"),
                        },
                        name: String::new(),
                        email,
                    };
                };
                let name = client.comment.clone();
                let presence = snapshot.presence(&email, &client.sub_id);
                let state = if client.sub_id.is_empty() {
                    BulkState::Blocked {
                        reason: format!("no subscription ID on {server}"),
                    }
                } else if presence.on_main {
                    BulkState::OnMain {
                        sub_id: client.sub_id.clone(),
                    }
                } else if !presence.conflicts.is_empty() {
                    let reasons: Vec<_> =
                        presence.conflicts.iter().map(ToString::to_string).collect();
                    BulkState::Blocked {
                        reason: reasons.join("; "),
                    }
                } else {
                    BulkState::Ready(link_plan(
                        &group,
                        servers,
                        client.clone(),
                        presence.existing,
                    ))
                };
                BulkItem { email, name, state }
            })
            .collect();
        Ok(BulkPlan {
            servers: servers.clone(),
            group,
            items,
        })
    }

    /// Creates the planned clients and subscriptions one client at a time. A failed client is
    /// rolled back and the next one tried, unless a server stopped responding.
    ///
    /// `on_progress` is called before each creation and can end the run there. As
    /// with [`Self::add_client`], the future must run to completion.
    pub async fn add_subscriptions(
        &self,
        plan: &BulkPlan,
        mut on_progress: impl FnMut(BulkProgress<'_>) -> ControlFlow<()> + Send,
    ) -> Result<Vec<BulkResult>> {
        let is_ready = |item: &&BulkItem| matches!(item.state, BulkState::Ready(_));
        let total = plan.items.iter().filter(is_ready).count();
        // Existing links can be shown without the pool servers.
        let servers = if total == 0 { &[][..] } else { &plan.servers };
        let targets = self.preflight(servers).await?;
        let snapshot = self.snapshot(servers).await?;
        let changed = || BulkOutcome::Failed {
            reason: "changed on the servers since the plan was made, nothing was done".into(),
        };

        let mut results = Vec::with_capacity(plan.items.len());
        let mut number = 0;
        let mut stopped = false;
        for item in &plan.items {
            let outcome = match &item.state {
                BulkState::Blocked { reason } => BulkOutcome::Failed {
                    reason: reason.clone(),
                },
                BulkState::OnMain { sub_id } => {
                    if snapshot.presence(&item.email, sub_id).on_main {
                        BulkOutcome::Existing {
                            url: targets.main.info.subscription_url(sub_id),
                        }
                    } else {
                        changed()
                    }
                }
                BulkState::Ready(add) => {
                    number += 1;
                    let progress = BulkProgress {
                        number,
                        total,
                        email: &item.email,
                    };
                    stopped = stopped || on_progress(progress).is_break();
                    let presence = snapshot.presence(&add.email, &add.sub_id);
                    if stopped {
                        BulkOutcome::NotAttempted
                    } else if presence.into_existing().ok().as_ref() != Some(&add.existing) {
                        changed()
                    } else {
                        match targets.create(add).await {
                            Ok(url) => BulkOutcome::Created { url },
                            Err(e) => {
                                stopped = e.server_down;
                                BulkOutcome::Failed {
                                    reason: e.error.to_string(),
                                }
                            }
                        }
                    }
                }
            };
            results.push(BulkResult {
                email: item.email.clone(),
                name: item.name.clone(),
                outcome,
            });
        }
        Ok(results)
    }

    /// Returns which servers have this very client. Fails if main has it too, or if
    /// another client occupies its email or subscription ID anywhere.
    async fn find_existing(
        &self,
        servers: &[String],
        email: &str,
        sub_id: &str,
    ) -> Result<Vec<String>> {
        self.snapshot(servers)
            .await?
            .presence(email, sub_id)
            .into_existing()
    }

    /// Reads the client lists of main and the given servers.
    async fn snapshot(&self, servers: &[String]) -> Result<Snapshot> {
        let panels = std::iter::once(Ok((MAIN, &self.main)))
            .chain(servers.iter().map(|s| Ok((s.as_str(), self.server(s)?))))
            .collect::<Result<Vec<_>>>()?;
        let lists = join_all(panels.iter().map(|(_, panel)| panel.clients())).await;
        let mut unavailable = Vec::new();
        let lists = panels
            .into_iter()
            .zip(lists)
            .filter_map(|((name, _), list)| {
                keep_ok(name, list, &mut unavailable).map(|list| (name.to_owned(), list))
            })
            .collect();
        if unavailable.is_empty() {
            Ok(Snapshot(lists))
        } else {
            Err(Error::Unavailable(unavailable))
        }
    }

    /// Checks main and the given servers, which must all be usable.
    async fn preflight<'a>(&'a self, servers: &'a [String]) -> Result<Targets<'a>> {
        let pool = servers
            .iter()
            .map(|name| Ok((name.as_str(), self.server(name)?)))
            .collect::<Result<Vec<_>>>()?;
        let (main_info, pool_infos) = futures_util::join!(
            self.main.probe(),
            join_all(pool.iter().map(|(_, panel)| panel.probe()))
        );
        let mut failures = Vec::new();
        let main_info = keep_ok(MAIN, main_info, &mut failures);
        let pool = pool
            .into_iter()
            .zip(pool_infos)
            .filter_map(|((name, panel), info)| {
                keep_ok(name, info, &mut failures).map(|info| Target { name, panel, info })
            })
            .collect();
        match main_info {
            Some(info) if failures.is_empty() => Ok(Targets {
                main: Target {
                    name: MAIN,
                    panel: &self.main,
                    info,
                },
                pool,
            }),
            _ => Err(Error::Unavailable(failures)),
        }
    }

    /// The servers of a group that must contain `server`.
    fn group_with(&self, group: &str, server: &str) -> Result<&Vec<String>> {
        let servers = self.group(group)?;
        if servers.iter().any(|s| s == server) {
            Ok(servers)
        } else {
            Err(Error::InvalidInput(format!(
                "server {server:?} is not in group {group:?}"
            )))
        }
    }

    fn server(&self, name: &str) -> Result<&XuiClient> {
        self.servers
            .get(name)
            .ok_or_else(|| Error::InvalidInput(format!("unknown server {name:?}")))
    }

    fn group(&self, name: &str) -> Result<&Vec<String>> {
        self.groups
            .get(name)
            .ok_or_else(|| Error::InvalidInput(format!("unknown group {name:?}")))
    }

    /// Validates the input and generates the client's identity. Sends nothing.
    pub fn plan_add(&self, client: NewClient) -> Result<AddPlan> {
        let servers = self.group(&client.group)?;
        let tag = client.tag.trim();
        if tag.is_empty() {
            return Err(Error::InvalidInput("tag is empty".into()));
        }
        // The same characters that the panel refuses in emails.
        let forbidden = |c: char| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\');
        if tag.contains(forbidden) {
            return Err(Error::InvalidInput(
                "tag must not contain spaces, '/' or '\\'".into(),
            ));
        }
        Ok(AddPlan {
            email: format!("{tag}-{}", random_id(EMAIL_SUFFIX_LEN)),
            sub_id: random_id(SUB_ID_LEN),
            servers: servers.clone(),
            existing: Vec::new(),
            client: NewClient {
                tag: tag.to_owned(),
                name: client.name.trim().to_owned(),
                group: client.group,
            },
        })
    }

    /// Creates the client on every server of the plan that lacks it, then on the main
    /// panel with links to all of them. On failure everything is rolled back.
    ///
    /// Must run to completion: dropping the future midway skips the rollback.
    pub async fn add_client(&self, plan: &AddPlan) -> Result<AddReport> {
        let targets = self.preflight(&plan.servers).await?;
        // A stale plan could make the rollback delete a client that was there before.
        if !plan.existing.is_empty()
            && self
                .find_existing(&plan.servers, &plan.email, &plan.sub_id)
                .await?
                != plan.existing
        {
            return Err(Error::InvalidInput(
                "clients on the servers have changed since the plan was made, try again".into(),
            ));
        }

        let subscription_url = targets.create(plan).await.map_err(|e| e.error)?;
        Ok(AddReport {
            email: plan.email.clone(),
            subscription_url,
            servers: plan.servers.clone(),
        })
    }

    /// Deletes the client from all servers and, if that succeeded everywhere,
    /// from the main panel.
    pub async fn delete_client(&self, client: &Client) -> DeleteReport {
        let mut report = DeleteReport {
            email: client.email.clone(),
            deleted_from: Vec::new(),
            not_found: Vec::new(),
            failures: Vec::new(),
        };
        // Without a subscription ID a match by email alone could hit someone else.
        if client.sub_id.is_empty() {
            report.not_found.extend(self.servers.keys().cloned());
        } else {
            let results = join_all(
                self.servers
                    .values()
                    .map(|panel| panel.delete_matching(&client.email, &client.sub_id)),
            )
            .await;
            for (name, result) in self.servers.keys().zip(results) {
                report.record(name, result);
            }
        }
        if report.failures.is_empty() {
            let result = self
                .main
                .delete_matching(&client.email, &client.sub_id)
                .await;
            report.record(MAIN, result);
        }
        report
    }

    fn panels(&self) -> impl Iterator<Item = (&str, &XuiClient)> {
        std::iter::once((MAIN, &self.main)).chain(
            self.servers
                .iter()
                .map(|(name, panel)| (name.as_str(), panel)),
        )
    }
}

impl DeleteReport {
    fn record(&mut self, server: &str, result: Result<bool, PanelError>) {
        match result {
            Ok(true) => self.deleted_from.push(server.to_owned()),
            Ok(false) => self.not_found.push(server.to_owned()),
            Err(e) => self.failures.push(failure(server, &e)),
        }
    }
}

/// Client lists by server, main first.
struct Snapshot(Vec<(String, Vec<Client>)>);

/// Where a client was found.
#[derive(Default)]
struct Presence {
    on_main: bool,
    /// Pool servers that have this very client.
    existing: Vec<String>,
    /// Other clients that occupy its email or subscription ID.
    conflicts: Vec<ServerFailure>,
}

impl Snapshot {
    fn client(&self, server: &str, email: &str) -> Option<&Client> {
        let (_, clients) = self.0.iter().find(|(name, _)| name == server)?;
        clients.iter().find(|c| c.email == email)
    }

    fn presence(&self, email: &str, sub_id: &str) -> Presence {
        let mut presence = Presence::default();
        let lowercase = email.to_lowercase();
        for (server, clients) in &self.0 {
            for client in clients {
                // Panels compare emails case-insensitively.
                let same_email = client.email.to_lowercase() == lowercase;
                let reason = match (same_email, client.sub_id == sub_id) {
                    (false, false) => continue,
                    (true, true) => {
                        if server == MAIN {
                            presence.on_main = true;
                        } else {
                            presence.existing.push(server.clone());
                        }
                        continue;
                    }
                    (true, false) => format!("{email} exists with a different subscription ID"),
                    (false, true) => {
                        format!("the subscription ID is already used by {}", client.email)
                    }
                };
                presence.conflicts.push(ServerFailure {
                    server: server.clone(),
                    reason,
                });
            }
        }
        if presence.on_main {
            let main = ServerFailure {
                server: MAIN.to_owned(),
                reason: format!("{email} already has a subscription"),
            };
            presence.conflicts.insert(0, main);
        }
        presence
    }
}

impl Presence {
    /// The servers that have the client, provided nothing prevents a subscription.
    fn into_existing(self) -> Result<Vec<String>> {
        if self.conflicts.is_empty() {
            Ok(self.existing)
        } else {
            Err(Error::Conflict(self.conflicts))
        }
    }
}

fn link_plan(group: &str, servers: &[String], client: Client, existing: Vec<String>) -> AddPlan {
    AddPlan {
        client: NewClient {
            group: group.to_owned(),
            tag: client.email.clone(),
            name: client.comment,
        },
        email: client.email,
        sub_id: client.sub_id,
        servers: servers.to_vec(),
        existing,
    }
}

/// Panels that passed the preflight.
struct Targets<'a> {
    main: Target<'a>,
    pool: Vec<Target<'a>>,
}

struct CreateError {
    error: Error,
    /// A server stopped responding or could not be cleaned, so that further
    /// attempts would likely fail in the same way.
    server_down: bool,
}

impl Targets<'_> {
    /// Creates one client, or rolls it back. Returns the subscription URL.
    async fn create(&self, plan: &AddPlan) -> Result<String, CreateError> {
        let missing: Vec<_> = self
            .pool
            .iter()
            .filter(|t| !plan.existing.iter().any(|name| name == t.name))
            .collect();
        let created = join_all(missing.iter().map(|t| t.create(plan))).await;
        let mut attempts: Vec<Attempt> = missing.into_iter().zip(created).collect();
        if attempts.iter().all(|(_, result)| result.is_ok()) {
            let result = create_on_main(&self.main, &self.pool, plan).await;
            attempts.push((&self.main, result));
        }
        if attempts.iter().all(|(_, result)| result.is_ok()) {
            return Ok(self.main.info.subscription_url(&plan.sub_id));
        }
        let unreachable = attempts
            .iter()
            .any(|(_, result)| matches!(result, Err(PanelError::Transport(_))));
        let (causes, not_cleaned) = roll_back(attempts, plan).await;
        Err(CreateError {
            server_down: unreachable || !not_cleaned.is_empty(),
            error: Error::AddFailed {
                causes,
                not_cleaned,
            },
        })
    }
}

struct Target<'a> {
    name: &'a str,
    panel: &'a XuiClient,
    info: PanelInfo,
}

type Attempt<'a> = (&'a Target<'a>, Result<(), PanelError>);

impl Target<'_> {
    async fn create(&self, plan: &AddPlan) -> Result<(), PanelError> {
        self.panel
            .create(&self.info, &plan.email, &plan.sub_id, &plan.client.name)
            .await
    }
}

async fn create_on_main(
    main: &Target<'_>,
    pool: &[Target<'_>],
    plan: &AddPlan,
) -> Result<(), PanelError> {
    main.create(plan).await?;
    let subscriptions: Vec<_> = pool
        .iter()
        .map(|t| ExternalSubscription {
            value: t.info.subscription_url(&plan.sub_id),
            remark: t.name.to_owned(),
        })
        .collect();
    main.panel
        .set_external_subscriptions(&plan.email, &subscriptions)
        .await
}

/// Cleans every attempted server, including failed ones: a timeout or a partial
/// failure may still have created the client there. Returns the causes and the
/// servers that could not be cleaned.
async fn roll_back(
    attempts: Vec<Attempt<'_>>,
    plan: &AddPlan,
) -> (Vec<ServerFailure>, Vec<ServerFailure>) {
    let cleaned = join_all(attempts.iter().map(|(target, result)| async move {
        if matches!(result, Err(PanelError::Transport(_))) {
            tokio::time::sleep(SETTLE_DELAY).await;
        }
        target
            .panel
            .delete_matching(&plan.email, &plan.sub_id)
            .await
            .err()
            .map(|e| failure(target.name, &e))
    }))
    .await;
    let causes = attempts
        .iter()
        .filter_map(|(t, result)| result.as_ref().err().map(|e| failure(t.name, e)))
        .collect();
    (causes, cleaned.into_iter().flatten().collect())
}

fn keep_ok<T>(
    server: &str,
    result: Result<T, PanelError>,
    failures: &mut Vec<ServerFailure>,
) -> Option<T> {
    result.map_err(|e| failures.push(failure(server, &e))).ok()
}

fn failure(server: &str, error: &PanelError) -> ServerFailure {
    ServerFailure {
        server: server.to_owned(),
        reason: error.to_string(),
    }
}

fn server_error(server: &str, error: PanelError) -> Error {
    Error::Server(failure(server, &error))
}

fn random_id(len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    (0..len)
        .map(|_| char::from(ALPHABET[rand::random_range(0..ALPHABET.len())]))
        .collect()
}
