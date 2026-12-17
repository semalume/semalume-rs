//! Canonical semantic vocabulary: role hierarchy and modifiers.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use crate::error::{Result, SemalumeError};

#[derive(Debug, Clone)]
pub struct RoleInfo {
    pub name: String,
    pub parent: Option<String>,
    pub lsp_type: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Vocabulary {
    pub version: String,
    pub roles: HashMap<String, RoleInfo>,
    pub modifiers: Vec<String>,
}

impl Vocabulary {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        let version = value
            .get("version")
            .and_then(Value::as_str)
            .ok_or_else(|| SemalumeError::MissingField { field: "version".to_string() })?
            .to_string();
        let mut roles = HashMap::new();
        for role in value
            .get("roles")
            .and_then(Value::as_array)
            .ok_or_else(|| SemalumeError::MissingField { field: "roles".to_string() })?
        {
            let name = role.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
            let parent = role.get("parent").and_then(Value::as_str).map(str::to_string);
            let lsp_type = role.get("lsp_type").and_then(Value::as_str).map(str::to_string);
            roles.insert(name.clone(), RoleInfo { name, parent, lsp_type });
        }
        let modifiers = value
            .get("modifiers")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("name").and_then(Value::as_str))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            version,
            roles,
            modifiers,
        })
    }

    pub fn role(&self, name: &str) -> Option<&RoleInfo> {
        self.roles.get(name)
    }

    pub fn role_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.roles.keys().cloned().collect();
        names.sort();
        names
    }

    /// Returns the role's ancestor chain from root to the role itself.
    pub fn role_chain(&self, role: &str) -> Vec<String> {
        let mut chain = Vec::new();
        let mut current = role.to_string();
        let mut guard = 0usize;
        loop {
            chain.push(current.clone());
            let parent = self.roles.get(&current).and_then(|info| info.parent.clone());
            match parent {
                Some(value) if guard < 64 => {
                    current = value;
                    guard += 1;
                }
                _ => break,
            }
        }
        chain.reverse();
        chain
    }
}
