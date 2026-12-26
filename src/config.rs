use std::{collections::HashSet, fmt, path::Path};

use indexmap::IndexMap;
use serde::{
    Deserialize, Deserializer,
    de::{Error as _, MapAccess, Visitor},
};
use url::Url;

use crate::{
    error::{Error, Result},
    service::MAIN,
};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub main: PanelConfig,
    #[serde(deserialize_with = "unique_map")]
    pub servers: IndexMap<String, PanelConfig>,
    /// Group name to server names, in file order.
    #[serde(deserialize_with = "unique_map")]
    pub groups: IndexMap<String, Vec<String>>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelConfig {
    pub url: Url,
    pub token: String,
    /// Overrides the subscription base URL reported by the panel.
    pub sub_url: Option<Url>,
}

impl fmt::Debug for PanelConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PanelConfig")
            .field("url", &self.url.as_str())
            .field("token", &"<redacted>")
            .field("sub_url", &self.sub_url.as_ref().map(Url::as_str))
            .finish()
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
        Self::parse(&text)
    }

    pub fn parse(yaml: &str) -> Result<Self> {
        let config: Self =
            serde_yaml_ng::from_str(yaml).map_err(|e| Error::Config(e.to_string()))?;
        config.validate().map_err(Error::Config)?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), String> {
        let mut urls = HashSet::new();
        let panels = std::iter::once((MAIN, &self.main))
            .chain(self.servers.iter().map(|(name, p)| (name.as_str(), p)));
        for (name, panel) in panels {
            for url in std::iter::once(&panel.url).chain(&panel.sub_url) {
                if !matches!(url.scheme(), "http" | "https") {
                    return Err(format!("{name}: {url} is not an http(s) URL"));
                }
            }
            if panel.token.trim().is_empty() {
                return Err(format!("{name}: token is empty"));
            }
            if !urls.insert(panel.url.as_str().trim_end_matches('/')) {
                return Err(format!("{name}: {} is configured twice", panel.url));
            }
        }
        if self.servers.contains_key(MAIN) {
            return Err(format!("server name {MAIN:?} is reserved"));
        }
        if self.groups.is_empty() {
            return Err("no groups defined".into());
        }
        for (group, servers) in &self.groups {
            if servers.is_empty() {
                return Err(format!("group {group:?} has no servers"));
            }
            let mut seen = HashSet::new();
            for server in servers {
                if !self.servers.contains_key(server) {
                    return Err(format!("group {group:?}: unknown server {server:?}"));
                }
                if !seen.insert(server) {
                    return Err(format!("group {group:?} lists {server:?} twice"));
                }
            }
        }
        Ok(())
    }
}

/// Like the default map deserializer, but a repeated key is an error instead of
/// silently replacing the earlier entry.
fn unique_map<'de, D, V>(deserializer: D) -> Result<IndexMap<String, V>, D::Error>
where
    D: Deserializer<'de>,
    V: Deserialize<'de>,
{
    struct Unique<V>(std::marker::PhantomData<V>);
    impl<'de, V: Deserialize<'de>> Visitor<'de> for Unique<V> {
        type Value = IndexMap<String, V>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a map")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
            let mut map = IndexMap::new();
            while let Some((key, value)) = access.next_entry::<String, V>()? {
                if map.contains_key(&key) {
                    return Err(A::Error::custom(format!("{key:?} is defined twice")));
                }
                map.insert(key, value);
            }
            Ok(map)
        }
    }
    deserializer.deserialize_map(Unique(std::marker::PhantomData))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../config.example.yml");

    fn error(yaml: &str) -> String {
        Config::parse(yaml).unwrap_err().to_string()
    }

    #[test]
    fn example_is_valid_and_keeps_order() {
        let config = Config::parse(EXAMPLE).unwrap();
        assert_eq!(config.groups["private"], ["nl1", "de1"]);
        assert_eq!(
            config.groups.keys().collect::<Vec<_>>(),
            ["private", "minimal"]
        );
        assert!(config.servers["de1"].sub_url.is_some());
    }

    #[test]
    fn debug_hides_tokens() {
        let debug = format!("{:?}", Config::parse(EXAMPLE).unwrap());
        assert!(!debug.contains("-token"), "{debug}");
    }

    #[test]
    fn rejects_bad_groups() {
        let with = |list| EXAMPLE.replace("minimal: [de1]", &format!("minimal: {list}"));
        assert!(error(&with("[nope]")).contains("unknown server \"nope\""));
        assert!(error(&with("[]")).contains("has no servers"));
        assert!(error(&with("[de1, de1]")).contains("twice"));
        assert!(error(&EXAMPLE.replace("minimal:", "private:")).contains("defined twice"));
    }

    #[test]
    fn rejects_bad_panels() {
        assert!(error(&EXAMPLE.replace("https://nl1", "ftp://nl1")).contains("http(s)"));
        assert!(Config::parse(&EXAMPLE.replace("https://nl1", "nl1")).is_err());
        assert!(error(&EXAMPLE.replace("//nl1.", "//main.")).contains("configured twice"));
        assert!(error(&EXAMPLE.replace("\"nl1-token\"", "\"\"")).contains("token is empty"));
        assert!(error(&EXAMPLE.replace("sub_url:", "suburl:")).contains("unknown field"));
        let reserved = EXAMPLE
            .replace("  nl1:", "  main:")
            .replace("[nl1,", "[main,");
        assert!(error(&reserved).contains("reserved"));
    }
}
