use std::time::Duration;

use futures_util::future::join_all;
use indexmap::IndexMap;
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
        let servers = self.group(&group)?;
        if !servers.contains(&server) {
            return Err(Error::InvalidInput(format!(
                "server {server:?} is not in group {group:?}"
            )));
        }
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
        Ok(AddPlan {
            servers: servers.clone(),
            existing,
            sub_id: client.sub_id,
            client: NewClient {
                group,
                tag: email.clone(),
                name: client.comment,
            },
            email,
        })
    }

    /// Returns which servers have this very client. Fails if main has it too, or if
    /// another client occupies its email or subscription ID anywhere.
    async fn find_existing(
        &self,
        servers: &[String],
        email: &str,
        sub_id: &str,
    ) -> Result<Vec<String>> {
        let panels = std::iter::once(Ok((MAIN, &self.main)))
            .chain(servers.iter().map(|s| Ok((s.as_str(), self.server(s)?))))
            .collect::<Result<Vec<_>>>()?;
        let lists = join_all(panels.iter().map(|(_, panel)| panel.clients())).await;
        let (mut unavailable, mut conflicts) = (Vec::new(), Vec::new());
        let mut existing = Vec::new();
        for ((name, _), clients) in panels.into_iter().zip(lists) {
            let Some(clients) = keep_ok(name, clients, &mut unavailable) else {
                continue;
            };
            for client in clients {
                // Panels compare emails case-insensitively.
                let same_email = client.email.to_lowercase() == email.to_lowercase();
                let reason = match (same_email, client.sub_id == sub_id) {
                    (false, false) => continue,
                    (true, true) if name != MAIN => {
                        existing.push(name.to_owned());
                        continue;
                    }
                    (true, true) => format!("{email} already has a subscription"),
                    (true, false) => {
                        format!("{email} exists with a different subscription ID")
                    }
                    (false, true) => {
                        format!("the subscription ID is already used by {}", client.email)
                    }
                };
                conflicts.push(ServerFailure {
                    server: name.to_owned(),
                    reason,
                });
            }
        }
        if !unavailable.is_empty() {
            Err(Error::Unavailable(unavailable))
        } else if !conflicts.is_empty() {
            Err(Error::Conflict(conflicts))
        } else {
            Ok(existing)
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
        let pool = plan
            .servers
            .iter()
            .map(|name| Ok((name.as_str(), self.server(name)?)))
            .collect::<Result<Vec<_>>>()?;

        let (main_info, pool_infos) = futures_util::join!(
            self.main.probe(),
            join_all(pool.iter().map(|(_, panel)| panel.probe()))
        );
        let mut failures = Vec::new();
        let main_info = keep_ok(MAIN, main_info, &mut failures);
        let targets: Vec<Target> = pool
            .into_iter()
            .zip(pool_infos)
            .filter_map(|((name, panel), info)| {
                keep_ok(name, info, &mut failures).map(|info| Target { name, panel, info })
            })
            .collect();
        let main = match main_info {
            Some(info) if failures.is_empty() => Target {
                name: MAIN,
                panel: &self.main,
                info,
            },
            _ => return Err(Error::Unavailable(failures)),
        };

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

        let missing: Vec<_> = targets
            .iter()
            .filter(|t| !plan.existing.iter().any(|name| name == t.name))
            .collect();
        let created = join_all(missing.iter().map(|t| t.create(plan))).await;
        let mut attempts: Vec<Attempt> = missing.into_iter().zip(created).collect();
        if attempts.iter().all(|(_, result)| result.is_ok()) {
            let result = create_on_main(&main, &targets, plan).await;
            attempts.push((&main, result));
        }
        if attempts.iter().any(|(_, result)| result.is_err()) {
            return Err(roll_back(attempts, plan).await);
        }
        Ok(AddReport {
            email: plan.email.clone(),
            subscription_url: main.info.subscription_url(&plan.sub_id),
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
/// failure may still have created the client there.
async fn roll_back(attempts: Vec<Attempt<'_>>, plan: &AddPlan) -> Error {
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
    Error::AddFailed {
        causes: attempts
            .iter()
            .filter_map(|(t, result)| result.as_ref().err().map(|e| failure(t.name, e)))
            .collect(),
        not_cleaned: cleaned.into_iter().flatten().collect(),
    }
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
