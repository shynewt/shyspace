//! Setting up a workspace's storage at Cloudflare with one code the person
//! makes there: the bucket, its two keys and the lock on messages. The code
//! could do anything in their account, so it is limited to an hour before
//! anything else, kept in memory only, and deleted at the end.

mod api;
mod dates;

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::{
    BucketConfig, NewStorage, Profile, StorageKey, Workspace, WorkspaceOptions, ops::new_random_id,
    workspaces::Workspaces,
};
use api::{Api, Right, has_status};
use dates::api_date;

const CODE_LIFETIME_SECONDS: i64 = 60 * 60;
/// New keys take a few seconds to work everywhere at Cloudflare.
const KEYS_WORK_WITHIN: Duration = Duration::from_secs(60);
const KEYS_RETRY: Duration = Duration::from_secs(2);
const CODE_PREFIX: &str = "cfat_";
const MAX_CODE_CHARS: usize = 200;
const MISSING_PERMISSION: &str = "This code is missing a permission. Cancel, and make a new one with the page shyspace opens, without changing it.";
const RIGHTS_NEEDED: [&str; 2] = ["Account API Tokens Write", "Workers R2 Storage Write"];

/// Where Cloudflare keeps the bucket's data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    Eu,
    Anywhere,
}

impl Place {
    fn jurisdiction(self) -> Option<&'static str> {
        match self {
            Self::Eu => Some("eu"),
            Self::Anywhere => None,
        }
    }
}

/// What the setup does, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupStep {
    LimitCode,
    MakeStorage,
    MakeKeys,
    ProtectMessages,
    CreateWorkspace,
    DeleteCode,
}

/// The workspace, on its new storage.
pub struct SetUp {
    pub workspace: Workspace,
    /// If not, it stops working within the hour.
    pub is_code_deleted: bool,
}

/// The account the code is for, and the code's own id in it.
struct Account {
    id: String,
    code_id: String,
}

/// One setup, which goes on where it stopped when run again after a failure.
pub struct CloudflareSetup {
    api: Api,
    place: Place,
    workspace_name: String,
    my_name: String,
    workspace_id: String,
    bucket: String,
    account: Option<Account>,
    is_code_limited: bool,
    /// Set before asking, as an answer that got lost may still have made it.
    may_have_bucket: bool,
    has_bucket: bool,
    may_have_keys: bool,
    main_key: Option<StorageKey>,
    members_key: Option<StorageKey>,
    is_locked: bool,
    /// The workspace is there: only the code may still be removed.
    is_done: bool,
    /// Cloudflare no longer takes the code, so nothing more can be done with it.
    is_code_dead: bool,
}

impl CloudflareSetup {
    pub fn new(code: &str, place: Place, workspace_name: &str, my_name: &str) -> Result<Self> {
        let code = checked_code(code)?;
        Self::through(Api::new(code)?, place, workspace_name, my_name)
    }

    /// Through a stand-in for Cloudflare's API.
    #[cfg(test)]
    pub(crate) fn at(
        base: &str,
        code: &str,
        place: Place,
        workspace_name: &str,
        my_name: &str,
    ) -> Result<Self> {
        Self::through(Api::at(base, code)?, place, workspace_name, my_name)
    }

    #[cfg(test)]
    pub(crate) fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    fn through(api: Api, place: Place, workspace_name: &str, my_name: &str) -> Result<Self> {
        crate::config::check_workspace_name(workspace_name)?;
        crate::workspace::checked_profile_name(my_name)?;
        Ok(Self {
            api,
            place,
            workspace_name: workspace_name.to_owned(),
            my_name: my_name.to_owned(),
            workspace_id: new_random_id(),
            bucket: format!("shyspace-{}", new_random_id()),
            account: None,
            is_code_limited: false,
            may_have_bucket: false,
            has_bucket: false,
            may_have_keys: false,
            main_key: None,
            members_key: None,
            is_locked: false,
            is_done: false,
            is_code_dead: false,
        })
    }

    /// Does what is left to do, saying each step as it starts.
    pub async fn run(
        &mut self,
        workspaces: &Workspaces,
        options: impl Into<WorkspaceOptions>,
        on_step: impl Fn(SetupStep),
    ) -> Result<SetUp> {
        ensure!(!self.is_done, "this setup is done already");
        on_step(SetupStep::LimitCode);
        self.limit_code().await?;
        on_step(SetupStep::MakeStorage);
        self.make_bucket().await?;
        on_step(SetupStep::MakeKeys);
        let storage = self.make_keys().await?;
        on_step(SetupStep::ProtectMessages);
        self.protect_messages().await?;
        on_step(SetupStep::CreateWorkspace);
        self.wait_for_keys(workspaces, &storage).await?;
        let profile = Profile {
            name: &self.my_name,
            is_bot: false,
        };
        let created = workspaces
            .create_as(
                self.workspace_id.clone(),
                &self.workspace_name,
                profile,
                storage,
                options,
            )
            .await;
        let workspace = match created {
            Ok(workspace) => workspace,
            Err(error) => {
                self.start_over_locally(workspaces).await?;
                return Err(error);
            }
        };
        self.is_done = true;
        on_step(SetupStep::DeleteCode);
        // The workspace works by now, so a code left over must not fail it.
        let deleted = self.delete_code().await;
        if let Err(error) = &deleted {
            warn!("the Cloudflare setup code wasn't deleted: {error:#}");
        }
        Ok(SetUp {
            workspace,
            is_code_deleted: deleted.is_ok(),
        })
    }

    /// Whether a failed setup can still go on or be undone.
    pub fn can_go_on(&self) -> bool {
        !self.is_done && !self.is_code_dead
    }

    /// Removes what a setup that failed has made, the code last: while
    /// something is left, it can be tried again. Says whether the code is
    /// gone, which it can't be made if it lacks that permission or
    /// Cloudflare never answered. A finished setup keeps its workspace.
    pub async fn undo(&mut self, workspaces: &Workspaces) -> Result<bool> {
        if self.account.is_none() {
            return Ok(false);
        }
        if !self.is_done
            && let Err(error) = self.remove_storage(workspaces).await
        {
            self.is_code_dead = has_status(&error, 401);
            let what_to_do = match self.is_code_dead {
                true => {
                    "The code no longer works, so shyspace couldn't remove everything. In Cloudflare, delete"
                }
                false => "shyspace couldn't remove everything. Try again, or in Cloudflare delete",
            };
            return Err(error.context(format!(
                "{what_to_do} the bucket {} (its lock rule first) and the two keys with that name",
                self.bucket
            )));
        }
        match self.delete_code().await {
            Ok(()) => Ok(true),
            Err(error) if has_status(&error, 403) => Ok(false),
            Err(error) => Err(error.context(
                "shyspace couldn't delete the code. Try again, or delete “shyspace setup” in Cloudflare yourself",
            )),
        }
    }

    /// The bucket, which only empties with its key, then the keys. Each is
    /// forgotten once gone, so an undo tried again goes on where it stopped,
    /// and a run after it makes new ones.
    async fn remove_storage(&mut self, workspaces: &Workspaces) -> Result<()> {
        if self.may_have_bucket {
            let account = self.account_id()?.to_owned();
            if self.has_bucket
                && self.unlock().await?
                && let Some(storage) = self.storage_so_far()?
            {
                workspaces
                    .empty_bucket(storage)
                    .await
                    .context("emptying the bucket")?;
            }
            self.api.delete_bucket(&account, &self.bucket, self.place).await?;
            (self.has_bucket, self.may_have_bucket) = (false, false);
        }
        if self.may_have_keys {
            let names = [self.key_name("main"), self.key_name("members")];
            // Forgotten first: if only one gets deleted, neither may be used again.
            (self.main_key, self.members_key) = (None, None);
            self.api.delete_keys_named(self.account_id()?, &names).await?;
            self.may_have_keys = false;
        }
        Ok(())
    }

    /// Takes the lock off; false if the bucket is gone already.
    async fn unlock(&mut self) -> Result<bool> {
        self.is_locked = false;
        match self
            .api
            .lock(self.account_id()?, &self.bucket, self.place, &[])
            .await
        {
            Err(error) if has_status(&error, 404) => Ok(false),
            unlocked => unlocked.map(|()| true),
        }
    }

    /// Clears a workspace whose making failed halfway, which can't be made
    /// again in the same folder, so the next try makes another.
    async fn start_over_locally(&mut self, workspaces: &Workspaces) -> Result<()> {
        workspaces
            .discard(&self.workspace_id)
            .await
            .context("clearing a workspace that wasn't finished")?;
        self.workspace_id = new_random_id();
        self.is_locked = false;
        Ok(())
    }

    async fn limit_code(&mut self) -> Result<()> {
        if self.is_code_limited {
            return Ok(());
        }
        let id = self.api.account().await?;
        let code_id = self.api.own_id(&id).await?;
        self.account = Some(Account {
            id: id.clone(),
            code_id: code_id.clone(),
        });
        let code = match self.api.token(&id, &code_id).await {
            Err(error) if has_status(&error, 403) => return Err(error.context(MISSING_PERMISSION)),
            code => code?,
        };
        let expiry = api_date(self.api.answered_at()? + CODE_LIFETIME_SECONDS);
        ensure!(
            RIGHTS_NEEDED.iter().all(|right| code.has_right(right)),
            MISSING_PERMISSION
        );
        if !code.expires_by(&expiry) {
            self.api.expire_at(&id, &code_id, &code, &expiry).await?;
        }
        self.is_code_limited = true;
        Ok(())
    }

    async fn make_bucket(&mut self) -> Result<()> {
        if self.has_bucket {
            return Ok(());
        }
        self.may_have_bucket = true;
        self.api
            .make_bucket(self.account_id()?, &self.bucket, self.place)
            .await?;
        self.has_bucket = true;
        Ok(())
    }

    async fn make_keys(&mut self) -> Result<NewStorage> {
        self.may_have_keys = true;
        let main = match &self.main_key {
            Some(key) => key.clone(),
            None => self.make_key("main", Right::ReadAndWrite).await?,
        };
        self.main_key = Some(main);
        let members = match &self.members_key {
            Some(key) => key.clone(),
            None => self.make_key("members", Right::Read).await?,
        };
        self.members_key = Some(members.clone());
        let settings = self.storage_so_far()?.context("the main key isn't made yet")?;
        NewStorage::entered(settings, Some(members))
    }

    /// The bucket with its main key, once there is one.
    fn storage_so_far(&self) -> Result<Option<BucketConfig>> {
        let Some(main) = &self.main_key else {
            return Ok(None);
        };
        let account = self.account_id()?;
        let host = match self.place.jurisdiction() {
            Some(jurisdiction) => format!("{account}.{jurisdiction}"),
            None => account.to_owned(),
        };
        Ok(Some(BucketConfig {
            endpoint: format!("https://{host}.r2.cloudflarestorage.com"),
            region: "auto".to_owned(),
            bucket: self.bucket.clone(),
            access_key_id: main.access_key_id.clone(),
            secret_access_key: main.secret_access_key.clone(),
        }))
    }

    async fn make_key(&self, whose: &str, right: Right) -> Result<StorageKey> {
        let (account, name) = (self.account_id()?, self.key_name(whose));
        // One made by a try whose answer got lost has a secret nobody knows.
        self.api
            .delete_keys_named(account, std::slice::from_ref(&name))
            .await?;
        self.api
            .make_key(account, &name, &self.bucket, self.place, right)
            .await
    }

    async fn protect_messages(&mut self) -> Result<()> {
        if self.is_locked {
            return Ok(());
        }
        let messages = format!("{}/ops/", self.workspace_id);
        self.api
            .lock(self.account_id()?, &self.bucket, self.place, &[messages])
            .await?;
        self.is_locked = true;
        Ok(())
    }

    async fn wait_for_keys(&self, workspaces: &Workspaces, storage: &NewStorage) -> Result<()> {
        let deadline = tokio::time::Instant::now() + KEYS_WORK_WITHIN;
        while let Err(error) = workspaces.check_storage(storage, &self.workspace_id).await {
            if tokio::time::Instant::now() >= deadline {
                return Err(error.context("The new storage isn't ready yet. Wait a minute and try again"));
            }
            tokio::time::sleep(KEYS_RETRY).await;
        }
        Ok(())
    }

    /// A code Cloudflare doesn't know any more is as good as deleted.
    async fn delete_code(&self) -> Result<()> {
        let account = self.account.as_ref().context("the account isn't known yet")?;
        match self.api.delete_token(&account.id, &account.code_id).await {
            Err(error) if !has_status(&error, 401) => Err(error),
            _ => Ok(()),
        }
    }

    fn account_id(&self) -> Result<&str> {
        Ok(&self.account.as_ref().context("the account isn't known yet")?.id)
    }

    /// Names the bucket too, so a person with several workspaces can tell the keys apart.
    fn key_name(&self, whose: &str) -> String {
        format!("shyspace {whose} ({})", self.bucket)
    }
}

fn checked_code(code: &str) -> Result<&str> {
    let code = code.trim();
    ensure!(
        code.starts_with(CODE_PREFIX)
            && code.len() <= MAX_CODE_CHARS
            && code
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')),
        "That isn't the code from Cloudflare. It starts with {CODE_PREFIX}."
    );
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_code_from_cloudflare_is_taken() {
        assert_eq!(checked_code(" cfat_Ab-1_x\n").unwrap(), "cfat_Ab-1_x");
        for wrong in ["", "hello", "cfut_abc", "cfat_a b", "cfat_a\r\nHost: evil"] {
            assert!(checked_code(wrong).is_err(), "{wrong:?}");
        }
    }
}
