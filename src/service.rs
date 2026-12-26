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

/// A validated addition with its generated identity, ready to be confirmed.
#[derive(Debug, Clone, Serialize)]
pub struct AddPlan {
    pub client: NewClient,
    pub email: String,
    pub sub_id: String,
    pub servers: Vec<String>,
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

    /// Validates the input and generates the client's identity. Sends nothing.
    pub fn plan_add(&self, client: NewClient) -> Result<AddPlan> {
        let servers = self
            .groups
            .get(&client.group)
            .ok_or_else(|| Error::InvalidInput(format!("unknown group {:?}", client.group)))?;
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
            client: NewClient {
                tag: tag.to_owned(),
                name: client.name.trim().to_owned(),
                group: client.group,
            },
        })
    }

    /// Creates the client on every server of the group, then on the main panel
    /// with links to all of them. On failure everything is rolled back.
    ///
    /// Must run to completion: dropping the future midway skips the rollback.
    pub async fn add_client(&self, plan: &AddPlan) -> Result<AddReport> {
        let pool = plan
            .servers
            .iter()
            .map(|name| match self.servers.get(name) {
                Some(panel) => Ok((name.as_str(), panel)),
                None => Err(Error::InvalidInput(format!("unknown server {name:?}"))),
            })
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

        let created = join_all(targets.iter().map(|t| t.create(plan))).await;
        let mut attempts: Vec<Attempt> = targets.iter().zip(created).collect();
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
