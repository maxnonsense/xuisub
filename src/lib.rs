//! Manage 3x-ui clients across a main panel and groups of pool servers.
//!
//! This crate contains no user interface code. Front ends (the bundled TUI, a
//! future web API) load a [`Config`], build a [`Manager`] and call its methods;
//! all requests and reports are serializable.

pub mod config;
pub mod error;
pub mod service;
pub mod xui;

pub use config::{Config, PanelConfig};
pub use error::{Error, Result, ServerFailure};
pub use service::{
    AddPlan, AddReport, BulkItem, BulkOutcome, BulkPlan, BulkProgress, BulkRequest, BulkResult,
    BulkState, DeleteReport, MAIN, Manager, NewClient, NewClients, NewPerson, NewSubscription,
    ServerStatus, Subscription,
};
pub use xui::Client;
