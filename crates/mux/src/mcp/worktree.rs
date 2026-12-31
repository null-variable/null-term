//! Gives agents a worktree of their own to work in.

use super::{
    Server, only_if,
    run::{RISKY, check_command, check_cwd, invalid},
};
use crate::{NewPane, Run};
use agent::worktree;
use mux_protocol::{McpPolicies, MuxError, SpawnTarget};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, path::PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateWorktree {
    branch: String,
    command: Option<String>,
    cwd: Option<PathBuf>,
}

impl Server {
    pub async fn create_worktree(&self, arguments: CreateWorktree) -> Result<Value, MuxError> {
        let CreateWorktree {
            branch,
            command,
            cwd,
        } = arguments;
        if let Some(command) = &command {
            check_command(command)?;
        }
        let cwd = match (cwd, self.own()) {
            (None, Some(own)) => self.mux.pane(own)?.cwd.lock().unwrap().clone(),
            (cwd, _) => cwd,
        };
        let cwd = cwd.ok_or_else(|| {
            let reason = "is needed, as no shell in a pane of your own tells its directory";
            invalid("cwd", reason)
        })?;
        check_cwd(&cwd)?;
        let (dir, name) = (cwd.clone(), branch.clone());
        let path = in_background(move || worktree::place(&dir, &name)).await?;

        let mut detail = format!(
            "Create the branch {branch} from {}\nIn {}",
            cwd.display(),
            path.display()
        );
        if agent::visible(&detail.replace('\n', "")) != detail.replace('\n', "") {
            return Err(invalid("branch", "leads to invisible characters"));
        }
        if let Some(command) = &command {
            detail = format!("{detail}\nThen run:\n{command}");
        }
        let is_risky = command.as_ref().is_some_and(|text| RISKY.is_match(text));
        let runs = command.is_some();
        // Or this would be a way around what the user says about commands.
        let choose = move |of: McpPolicies| match runs {
            true => of.worktrees.max(of.run).max(only_if(is_risky, of.harmful)),
            false => of.worktrees,
        };
        self.permit("create_worktree", choose, self.own(), detail, is_risky)
            .await?;

        // It may be gone by now.
        check_cwd(&cwd)?;
        let size = self.size()?;
        let (name, target) = (branch.clone(), path.clone());
        in_background(move || worktree::add(&cwd, &name, &target)).await?;
        let id = self.open(NewPane {
            target: SpawnTarget::NewTab {
                window: self.window(),
            },
            run: command.map_or(Run::Shell, Run::Script),
            cwd: Some(path.clone()),
            host: None,
            env: Vec::new(),
            size,
        })?;
        Ok(json!({ "pane": id, "path": path, "branch": branch }))
    }
}

/// Git can take long in large repositories, and runs the user's hooks.
async fn in_background<T: Send + 'static>(
    run: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, MuxError> {
    let result = tokio::task::spawn_blocking(run).await;
    result
        .map_err(io::Error::other)
        .flatten()
        .map_err(|error| invalid("branch", error.to_string()))
}
