//! The accounts store (`<data_dir>/strata-mod-host.db`): users, their sign-in identities, sessions, API tokens,
//! teams, invites, email links, the upload log, modpacks and package likes. Secrets handed to people are stored as
//! sha256 hashes.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, ErrorCode, OptionalExtension, Row, params};

pub type DbResult<T> = rusqlite::Result<T>;

const SCHEMA: &str = "
CREATE TABLE users (
    id INTEGER PRIMARY KEY,
    username TEXT NOT NULL UNIQUE COLLATE NOCASE,
    state TEXT NOT NULL CHECK (state IN ('pending', 'active', 'disabled')),
    created INTEGER NOT NULL
);
CREATE TABLE identities (
    key TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    display TEXT NOT NULL,
    password_hash TEXT,
    verified INTEGER,
    created INTEGER NOT NULL
);
CREATE INDEX identities_user ON identities(user_id);
CREATE TABLE sessions (
    hash TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    csrf TEXT NOT NULL,
    created INTEGER NOT NULL,
    expires INTEGER NOT NULL
);
CREATE TABLE api_tokens (
    id INTEGER PRIMARY KEY,
    hash TEXT NOT NULL UNIQUE,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    created INTEGER NOT NULL,
    last_used INTEGER
);
CREATE TABLE teams (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    created INTEGER NOT NULL
);
CREATE TABLE team_members (
    team_id INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('owner', 'member')),
    PRIMARY KEY (team_id, user_id)
);
CREATE TABLE invites (
    id INTEGER PRIMARY KEY,
    hash TEXT NOT NULL UNIQUE,
    created_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    note TEXT NOT NULL,
    created INTEGER NOT NULL,
    expires INTEGER NOT NULL,
    used_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    used_at INTEGER
);
CREATE TABLE email_tokens (
    hash TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    purpose TEXT NOT NULL CHECK (purpose IN ('verify', 'reset')),
    address TEXT NOT NULL,
    expires INTEGER NOT NULL,
    used INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE uploads (
    id INTEGER PRIMARY KEY,
    uploader TEXT NOT NULL,
    user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
    community TEXT NOT NULL,
    full_name TEXT NOT NULL,
    at INTEGER NOT NULL
);
";

/// Schema 2. Owner and name are matched without regard to case, like teams and packages.
const MODPACKS: &str = "
CREATE TABLE modpacks (
    id INTEGER PRIMARY KEY,
    community TEXT NOT NULL,
    owner TEXT NOT NULL COLLATE NOCASE,
    name TEXT NOT NULL COLLATE NOCASE,
    description TEXT NOT NULL,
    created INTEGER NOT NULL,
    updated INTEGER NOT NULL,
    latest INTEGER NOT NULL,
    UNIQUE (community, owner, name)
);
CREATE TABLE modpack_revisions (
    modpack_id INTEGER NOT NULL REFERENCES modpacks(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    definition TEXT NOT NULL,
    changelog TEXT NOT NULL,
    created INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    PRIMARY KEY (modpack_id, revision)
);
ALTER TABLE api_tokens ADD COLUMN scope TEXT NOT NULL DEFAULT 'all';
";

/// Schema 3. Read only for the modpack's own page, so listings do not carry it.
const MODPACK_README: &str = "
ALTER TABLE modpacks ADD COLUMN readme TEXT NOT NULL DEFAULT '';
";

/// Schema 4. A like is for a package (`Owner-Name`, matched exactly like package paths), not a version.
const PACKAGE_LIKES: &str = "
CREATE TABLE package_likes (
    community TEXT NOT NULL,
    package TEXT NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created INTEGER NOT NULL,
    PRIMARY KEY (community, package, user_id)
);
";

/// Schema 5. The sha256 of the modpack's icon in the blob store, or empty for none.
const MODPACK_ICON: &str = "
ALTER TABLE modpacks ADD COLUMN icon TEXT NOT NULL DEFAULT '';
";

/// Applied in order; `PRAGMA user_version` counts how many a database has had.
const MIGRATIONS: &[&str] = &[SCHEMA, MODPACKS, MODPACK_README, PACKAGE_LIKES, MODPACK_ICON];

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn is_unique_violation(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(err, _) if err.code == ErrorCode::ConstraintViolation)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserState {
    Pending,
    Active,
    Disabled,
}

impl UserState {
    pub fn as_str(self) -> &'static str {
        match self {
            UserState::Pending => "pending",
            UserState::Active => "active",
            UserState::Disabled => "disabled",
        }
    }

    fn parse(s: &str) -> UserState {
        match s {
            "active" => UserState::Active,
            "disabled" => UserState::Disabled,
            _ => UserState::Pending,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Owner,
    Member,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Member => "member",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "owner" => Some(Role::Owner),
            "member" => Some(Role::Member),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmailPurpose {
    Verify,
    Reset,
}

impl EmailPurpose {
    fn as_str(self) -> &'static str {
        match self {
            EmailPurpose::Verify => "verify",
            EmailPurpose::Reset => "reset",
        }
    }
}

#[derive(Debug, Clone)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub state: UserState,
    pub created: i64,
}

#[derive(Debug, Clone)]
pub struct Identity {
    pub key: String,
    pub user_id: i64,
    pub display: String,
    pub password_hash: Option<String>,
    pub verified: Option<i64>,
}

impl Identity {
    pub fn email(&self) -> Option<&str> {
        self.key.strip_prefix("email:")
    }
}

#[derive(Debug, Clone)]
pub struct Team {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct Member {
    pub user_id: i64,
    pub username: String,
    pub role: Role,
}

#[derive(Debug, Clone)]
pub struct ApiToken {
    pub id: i64,
    pub name: String,
    pub created: i64,
    pub last_used: Option<i64>,
    pub scope: TokenScope,
}

/// What a token may publish. Tokens handed to Strata only push modpacks, so a leaked one cannot publish mod files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenScope {
    All,
    Modpacks,
}

impl TokenScope {
    pub fn as_str(self) -> &'static str {
        match self {
            TokenScope::All => "all",
            TokenScope::Modpacks => "modpacks",
        }
    }

    fn parse(s: &str) -> TokenScope {
        match s {
            "modpacks" => TokenScope::Modpacks,
            _ => TokenScope::All,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Modpack {
    pub id: i64,
    pub community: String,
    pub owner: String,
    pub name: String,
    pub description: String,
    pub created: i64,
    pub updated: i64,
    pub latest: i64,
    /// The sha256 of its icon in the blob store, or empty.
    pub icon: String,
}

#[derive(Debug, Clone)]
pub struct Revision {
    pub revision: i64,
    /// The definition's JSON, checked before it was stored.
    pub definition: String,
    pub changelog: String,
    pub created: i64,
    pub created_by: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModpackSort {
    Updated,
    Created,
    Name,
}

pub struct NewRevision<'a> {
    pub community: &'a str,
    pub owner: &'a str,
    pub name: &'a str,
    /// The revision the push was made from: `None` creates the modpack.
    pub base: Option<i64>,
    pub definition: &'a str,
    pub changelog: &'a str,
    /// Replaces the stored description when given.
    pub description: Option<&'a str>,
    /// Replaces the stored README when given.
    pub readme: Option<&'a str>,
    /// Replaces the stored icon's sha256 when given.
    pub icon: Option<&'a str>,
    pub created_by: &'a str,
}

#[derive(Debug)]
pub enum PushError {
    /// Someone pushed since `base`; the latest revision is this.
    Stale(i64),
    /// The modpack exists already (a push without a base); its latest revision is this.
    Exists(i64),
    /// A push with a base to a modpack that does not exist.
    Missing,
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for PushError {
    fn from(e: rusqlite::Error) -> Self {
        PushError::Db(e)
    }
}

#[derive(Debug, Clone)]
pub struct Invite {
    pub id: i64,
    pub note: String,
    pub created_by: Option<String>,
    pub expires: i64,
    pub used_by: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UploadRecord {
    pub uploader: String,
    pub community: String,
    pub full_name: String,
    pub at: i64,
}

#[derive(Debug)]
pub enum CreateError {
    /// The identity was linked to an account in the meantime.
    IdentityTaken,
    /// The invite was used up or expired in the meantime.
    InviteGone,
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for CreateError {
    fn from(e: rusqlite::Error) -> Self {
        CreateError::Db(e)
    }
}

pub struct NewAccount<'a> {
    /// Tried as is, then with 2, 3, ... appended until it is free.
    pub username: &'a str,
    pub state: UserState,
    pub key: &'a str,
    pub display: &'a str,
    pub password_hash: Option<&'a str>,
    pub invite_hash: Option<&'a str>,
}

pub struct Db {
    conn: Mutex<Connection>,
}

fn user_row(row: &Row) -> rusqlite::Result<User> {
    Ok(User {
        id: row.get(0)?,
        username: row.get(1)?,
        state: UserState::parse(&row.get::<_, String>(2)?),
        created: row.get(3)?,
    })
}

fn identity_row(row: &Row) -> rusqlite::Result<Identity> {
    Ok(Identity {
        key: row.get(0)?,
        user_id: row.get(1)?,
        display: row.get(2)?,
        password_hash: row.get(3)?,
        verified: row.get(4)?,
    })
}

fn modpack_row(row: &Row) -> rusqlite::Result<Modpack> {
    Ok(Modpack {
        id: row.get(0)?,
        community: row.get(1)?,
        owner: row.get(2)?,
        name: row.get(3)?,
        description: row.get(4)?,
        created: row.get(5)?,
        updated: row.get(6)?,
        latest: row.get(7)?,
        icon: row.get(8)?,
    })
}

fn revision_row(row: &Row) -> rusqlite::Result<Revision> {
    Ok(Revision {
        revision: row.get(0)?,
        definition: row.get(1)?,
        changelog: row.get(2)?,
        created: row.get(3)?,
        created_by: row.get(4)?,
    })
}

const MODPACK_COLUMNS: &str = "id, community, owner, name, description, created, updated, latest, icon";
const REVISION_COLUMNS: &str = "revision, definition, changelog, created, created_by";

const USER_COLUMNS: &str = "users.id, users.username, users.state, users.created";
const IDENTITY_COLUMNS: &str = "key, user_id, display, password_hash, verified";

impl Db {
    pub fn open(path: &Path) -> Result<Db, String> {
        let fail = |e: rusqlite::Error| format!("{}: {e}", path.display());
        let conn = Connection::open(path).map_err(fail)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")
            .map_err(fail)?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(fail)?;
        if version > MIGRATIONS.len() as i64 {
            return Err(format!("{} was written by a newer Strata Mod Host (schema {version})", path.display()));
        }
        for (done, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            conn.execute_batch(&format!("BEGIN; {sql} PRAGMA user_version = {}; COMMIT;", done + 1)).map_err(fail)?;
        }
        Ok(Db { conn: Mutex::new(conn) })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn purge_expired(&self) -> DbResult<()> {
        let now = now();
        let conn = self.conn();
        conn.execute("DELETE FROM sessions WHERE expires <= ?1", [now])?;
        conn.execute("DELETE FROM email_tokens WHERE expires <= ?1 OR used = 1", [now])?;
        Ok(())
    }

    /// Creates a user with one identity, and uses up the invite, all at once.
    pub fn create_account(&self, a: &NewAccount) -> Result<User, CreateError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let now = now();
        if tx.query_row("SELECT 1 FROM identities WHERE key = ?1", [a.key], |_| Ok(())).optional()?.is_some() {
            return Err(CreateError::IdentityTaken);
        }
        let mut username = a.username.to_string();
        for n in 2.. {
            let taken =
                tx.query_row("SELECT 1 FROM users WHERE username = ?1", [&username], |_| Ok(())).optional()?.is_some();
            if !taken {
                break;
            }
            let suffix = n.to_string();
            let base: String = a.username.chars().take(32 - suffix.len()).collect();
            username = format!("{base}{suffix}");
        }
        tx.execute(
            "INSERT INTO users (username, state, created) VALUES (?1, ?2, ?3)",
            params![username, a.state.as_str(), now],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO identities (key, user_id, display, password_hash, verified, created) VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
            params![a.key, id, a.display, a.password_hash, now],
        )?;
        if let Some(hash) = a.invite_hash {
            let used = tx.execute(
                "UPDATE invites SET used_by = ?1, used_at = ?2 WHERE hash = ?3 AND used_by IS NULL AND expires > ?2",
                params![id, now, hash],
            )?;
            if used == 0 {
                return Err(CreateError::InviteGone);
            }
        }
        tx.commit()?;
        Ok(User { id, username, state: a.state, created: now })
    }

    pub fn user(&self, id: i64) -> DbResult<Option<User>> {
        self.conn().query_row(&format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1"), [id], user_row).optional()
    }

    pub fn user_by_name(&self, username: &str) -> DbResult<Option<User>> {
        self.conn()
            .query_row(&format!("SELECT {USER_COLUMNS} FROM users WHERE username = ?1"), [username], user_row)
            .optional()
    }

    /// Every account, the ones waiting for approval first.
    pub fn users(&self) -> DbResult<Vec<User>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {USER_COLUMNS} FROM users ORDER BY state = 'pending' DESC, username COLLATE NOCASE"
        ))?;
        stmt.query_map([], user_row)?.collect()
    }

    pub fn set_state(&self, id: i64, state: UserState) -> DbResult<()> {
        self.conn().execute("UPDATE users SET state = ?1 WHERE id = ?2", params![state.as_str(), id])?;
        Ok(())
    }

    /// Fails with a unique violation when the name is taken.
    pub fn rename(&self, id: i64, username: &str) -> DbResult<()> {
        self.conn().execute("UPDATE users SET username = ?1 WHERE id = ?2", params![username, id])?;
        Ok(())
    }

    pub fn identity(&self, key: &str) -> DbResult<Option<Identity>> {
        self.conn()
            .query_row(&format!("SELECT {IDENTITY_COLUMNS} FROM identities WHERE key = ?1"), [key], identity_row)
            .optional()
    }

    pub fn identities(&self, user_id: i64) -> DbResult<Vec<Identity>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare(&format!("SELECT {IDENTITY_COLUMNS} FROM identities WHERE user_id = ?1 ORDER BY created"))?;
        stmt.query_map([user_id], identity_row)?.collect()
    }

    /// Fails with a unique violation when the identity belongs to someone.
    pub fn add_identity(&self, user_id: i64, key: &str, display: &str) -> DbResult<()> {
        self.conn().execute(
            "INSERT INTO identities (key, user_id, display, created) VALUES (?1, ?2, ?3, ?4)",
            params![key, user_id, display, now()],
        )?;
        Ok(())
    }

    pub fn set_display(&self, key: &str, display: &str) -> DbResult<()> {
        self.conn().execute("UPDATE identities SET display = ?1 WHERE key = ?2", params![display, key])?;
        Ok(())
    }

    /// Removes an identity unless it is the account's last one.
    pub fn unlink_identity(&self, user_id: i64, key: &str) -> DbResult<bool> {
        let conn = self.conn();
        let count: i64 =
            conn.query_row("SELECT COUNT(*) FROM identities WHERE user_id = ?1", [user_id], |r| r.get(0))?;
        if count < 2 {
            return Ok(false);
        }
        Ok(conn.execute("DELETE FROM identities WHERE user_id = ?1 AND key = ?2", params![user_id, key])? > 0)
    }

    pub fn set_password(&self, key: &str, hash: &str) -> DbResult<()> {
        self.conn().execute("UPDATE identities SET password_hash = ?1 WHERE key = ?2", params![hash, key])?;
        Ok(())
    }

    /// Marks `email:<address>` of the user verified. When the user's email identity has another address
    /// (a change of address), its key moves to the new one; that fails when another account has it.
    pub fn verify_email(&self, user_id: i64, address: &str) -> DbResult<bool> {
        let conn = self.conn();
        let key = format!("email:{address}");
        let current: Option<String> = conn
            .query_row("SELECT key FROM identities WHERE user_id = ?1 AND key LIKE 'email:%'", [user_id], |r| r.get(0))
            .optional()?;
        let Some(current) = current else { return Ok(false) };
        conn.execute(
            "UPDATE identities SET key = ?1, display = ?2, verified = ?3 WHERE key = ?4",
            params![key, address, now(), current],
        )?;
        Ok(true)
    }

    pub fn create_session(&self, hash: &str, user_id: i64, csrf: &str, expires: i64) -> DbResult<()> {
        self.conn().execute(
            "INSERT INTO sessions (hash, user_id, csrf, created, expires) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![hash, user_id, csrf, now(), expires],
        )?;
        Ok(())
    }

    /// The signed-in user and the session's CSRF token.
    pub fn session(&self, hash: &str) -> DbResult<Option<(User, String)>> {
        self.conn()
            .query_row(
                &format!(
                    "SELECT {USER_COLUMNS}, sessions.csrf FROM sessions JOIN users ON users.id = sessions.user_id \
                     WHERE sessions.hash = ?1 AND sessions.expires > ?2"
                ),
                params![hash, now()],
                |r| Ok((user_row(r)?, r.get(4)?)),
            )
            .optional()
    }

    pub fn delete_session(&self, hash: &str) -> DbResult<()> {
        self.conn().execute("DELETE FROM sessions WHERE hash = ?1", [hash])?;
        Ok(())
    }

    /// Signs the user out everywhere, except the session `keep` when given.
    pub fn delete_sessions(&self, user_id: i64, keep: Option<&str>) -> DbResult<()> {
        self.conn().execute("DELETE FROM sessions WHERE user_id = ?1 AND hash IS NOT ?2", params![user_id, keep])?;
        Ok(())
    }

    pub fn create_token(&self, user_id: i64, hash: &str, name: &str) -> DbResult<()> {
        self.create_scoped_token(user_id, hash, name, TokenScope::All)
    }

    pub fn create_scoped_token(&self, user_id: i64, hash: &str, name: &str, scope: TokenScope) -> DbResult<()> {
        self.conn().execute(
            "INSERT INTO api_tokens (hash, user_id, name, created, scope) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![hash, user_id, name, now(), scope.as_str()],
        )?;
        Ok(())
    }

    pub fn tokens(&self, user_id: i64) -> DbResult<Vec<ApiToken>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, name, created, last_used, scope FROM api_tokens WHERE user_id = ?1 ORDER BY created",
        )?;
        stmt.query_map([user_id], |r| {
            Ok(ApiToken {
                id: r.get(0)?,
                name: r.get(1)?,
                created: r.get(2)?,
                last_used: r.get(3)?,
                scope: TokenScope::parse(&r.get::<_, String>(4)?),
            })
        })?
        .collect()
    }

    pub fn token_scope(&self, hash: &str) -> DbResult<Option<TokenScope>> {
        self.conn()
            .query_row("SELECT scope FROM api_tokens WHERE hash = ?1", [hash], |r| r.get::<_, String>(0))
            .optional()
            .map(|s| s.map(|s| TokenScope::parse(&s)))
    }

    /// The token's owner, without recording the use.
    pub fn find_token_user(&self, hash: &str) -> DbResult<Option<User>> {
        self.conn()
            .query_row(
                &format!(
                    "SELECT {USER_COLUMNS} FROM api_tokens JOIN users ON users.id = api_tokens.user_id \
                     WHERE api_tokens.hash = ?1"
                ),
                [hash],
                user_row,
            )
            .optional()
    }

    /// The token's owner, recording the use.
    pub fn token_user(&self, hash: &str) -> DbResult<Option<User>> {
        let user = self.find_token_user(hash)?;
        if user.is_some() {
            self.conn().execute("UPDATE api_tokens SET last_used = ?1 WHERE hash = ?2", params![now(), hash])?;
        }
        Ok(user)
    }

    pub fn delete_token(&self, user_id: i64, id: i64) -> DbResult<bool> {
        Ok(self.conn().execute("DELETE FROM api_tokens WHERE id = ?1 AND user_id = ?2", params![id, user_id])? > 0)
    }

    pub fn delete_tokens(&self, user_id: i64) -> DbResult<()> {
        self.conn().execute("DELETE FROM api_tokens WHERE user_id = ?1", [user_id])?;
        Ok(())
    }

    /// Creates the team with `owner` as its owner. Fails with a unique violation when the name is taken.
    pub fn create_team(&self, name: &str, owner: i64) -> DbResult<Team> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("INSERT INTO teams (name, created) VALUES (?1, ?2)", params![name, now()])?;
        let id = tx.last_insert_rowid();
        tx.execute("INSERT INTO team_members (team_id, user_id, role) VALUES (?1, ?2, 'owner')", params![id, owner])?;
        tx.commit()?;
        Ok(Team { id, name: name.to_string() })
    }

    pub fn team_by_name(&self, name: &str) -> DbResult<Option<Team>> {
        self.conn()
            .query_row("SELECT id, name FROM teams WHERE name = ?1", [name], |r| {
                Ok(Team { id: r.get(0)?, name: r.get(1)? })
            })
            .optional()
    }

    pub fn team(&self, id: i64) -> DbResult<Option<Team>> {
        self.conn()
            .query_row("SELECT id, name FROM teams WHERE id = ?1", [id], |r| {
                Ok(Team { id: r.get(0)?, name: r.get(1)? })
            })
            .optional()
    }

    /// Every team with its member count.
    pub fn teams(&self) -> DbResult<Vec<(Team, i64)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT teams.id, teams.name, COUNT(team_members.user_id) FROM teams \
             LEFT JOIN team_members ON team_members.team_id = teams.id GROUP BY teams.id ORDER BY teams.name COLLATE NOCASE",
        )?;
        stmt.query_map([], |r| Ok((Team { id: r.get(0)?, name: r.get(1)? }, r.get(2)?)))?.collect()
    }

    pub fn teams_of(&self, user_id: i64) -> DbResult<Vec<(Team, Role)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT teams.id, teams.name, team_members.role FROM team_members JOIN teams ON teams.id = team_members.team_id \
             WHERE team_members.user_id = ?1 ORDER BY teams.name COLLATE NOCASE",
        )?;
        stmt.query_map([user_id], |r| {
            let role = Role::parse(&r.get::<_, String>(2)?).unwrap_or(Role::Member);
            Ok((Team { id: r.get(0)?, name: r.get(1)? }, role))
        })?
        .collect()
    }

    pub fn members(&self, team_id: i64) -> DbResult<Vec<Member>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT users.id, users.username, team_members.role FROM team_members JOIN users ON users.id = team_members.user_id \
             WHERE team_members.team_id = ?1 ORDER BY team_members.role = 'owner' DESC, users.username COLLATE NOCASE",
        )?;
        stmt.query_map([team_id], |r| {
            let role = Role::parse(&r.get::<_, String>(2)?).unwrap_or(Role::Member);
            Ok(Member { user_id: r.get(0)?, username: r.get(1)?, role })
        })?
        .collect()
    }

    /// Adds the user, or changes their role when they are a member already.
    pub fn set_member(&self, team_id: i64, user_id: i64, role: Role) -> DbResult<()> {
        self.conn().execute(
            "INSERT INTO team_members (team_id, user_id, role) VALUES (?1, ?2, ?3) \
             ON CONFLICT (team_id, user_id) DO UPDATE SET role = excluded.role",
            params![team_id, user_id, role.as_str()],
        )?;
        Ok(())
    }

    pub fn remove_member(&self, team_id: i64, user_id: i64) -> DbResult<()> {
        self.conn()
            .execute("DELETE FROM team_members WHERE team_id = ?1 AND user_id = ?2", params![team_id, user_id])?;
        Ok(())
    }

    pub fn delete_team(&self, team_id: i64) -> DbResult<()> {
        self.conn().execute("DELETE FROM teams WHERE id = ?1", [team_id])?;
        Ok(())
    }

    pub fn create_invite(&self, hash: &str, created_by: i64, note: &str, expires: i64) -> DbResult<()> {
        self.conn().execute(
            "INSERT INTO invites (hash, created_by, note, created, expires) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![hash, created_by, note, now(), expires],
        )?;
        Ok(())
    }

    /// Whether the invite can still be used.
    pub fn invite_open(&self, hash: &str) -> DbResult<bool> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM invites WHERE hash = ?1 AND used_by IS NULL AND expires > ?2",
                params![hash, now()],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Recent invites, open ones first.
    pub fn invites(&self) -> DbResult<Vec<Invite>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT invites.id, invites.note, creator.username, invites.expires, used.username FROM invites \
             LEFT JOIN users AS creator ON creator.id = invites.created_by \
             LEFT JOIN users AS used ON used.id = invites.used_by \
             ORDER BY invites.used_at IS NOT NULL, invites.created DESC LIMIT 100",
        )?;
        stmt.query_map([], |r| {
            Ok(Invite { id: r.get(0)?, note: r.get(1)?, created_by: r.get(2)?, expires: r.get(3)?, used_by: r.get(4)? })
        })?
        .collect()
    }

    pub fn delete_invite(&self, id: i64) -> DbResult<()> {
        self.conn().execute("DELETE FROM invites WHERE id = ?1 AND used_by IS NULL", [id])?;
        Ok(())
    }

    pub fn create_email_token(
        &self,
        hash: &str,
        user_id: i64,
        purpose: EmailPurpose,
        address: &str,
        expires: i64,
    ) -> DbResult<()> {
        self.conn().execute(
            "INSERT INTO email_tokens (hash, user_id, purpose, address, expires) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![hash, user_id, purpose.as_str(), address, expires],
        )?;
        Ok(())
    }

    /// The link's user and address while it is unused and unexpired.
    pub fn email_token(&self, hash: &str, purpose: EmailPurpose) -> DbResult<Option<(i64, String)>> {
        self.conn()
            .query_row(
                "SELECT user_id, address FROM email_tokens WHERE hash = ?1 AND purpose = ?2 AND used = 0 AND expires > ?3",
                params![hash, purpose.as_str(), now()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
    }

    /// Uses the link up; `None` when it was used or expired.
    pub fn take_email_token(&self, hash: &str, purpose: EmailPurpose) -> DbResult<Option<(i64, String)>> {
        let found = self.email_token(hash, purpose)?;
        if found.is_some()
            && self.conn().execute("UPDATE email_tokens SET used = 1 WHERE hash = ?1 AND used = 0", [hash])? == 0
        {
            return Ok(None);
        }
        Ok(found)
    }

    pub fn log_upload(&self, uploader: &str, user_id: Option<i64>, community: &str, full_name: &str) -> DbResult<()> {
        self.conn().execute(
            "INSERT INTO uploads (uploader, user_id, community, full_name, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![uploader, user_id, community, full_name, now()],
        )?;
        Ok(())
    }

    pub fn recent_uploads(&self, limit: i64) -> DbResult<Vec<UploadRecord>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT uploader, community, full_name, at FROM uploads ORDER BY id DESC LIMIT ?1")?;
        stmt.query_map([limit], |r| {
            Ok(UploadRecord { uploader: r.get(0)?, community: r.get(1)?, full_name: r.get(2)?, at: r.get(3)? })
        })?
        .collect()
    }

    /// Stores a new revision of a modpack, creating the modpack for its first one. Returns the revision's number.
    pub fn push_revision(&self, r: &NewRevision) -> Result<i64, PushError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let now = now();
        let found: Option<(i64, i64)> = tx
            .query_row(
                "SELECT id, latest FROM modpacks WHERE community = ?1 AND owner = ?2 AND name = ?3",
                params![r.community, r.owner, r.name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (id, revision) = match (found, r.base) {
            (None, None) => {
                tx.execute(
                    "INSERT INTO modpacks (community, owner, name, description, readme, icon, created, updated, latest) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, 1)",
                    params![
                        r.community,
                        r.owner,
                        r.name,
                        r.description.unwrap_or(""),
                        r.readme.unwrap_or(""),
                        r.icon.unwrap_or(""),
                        now
                    ],
                )?;
                (tx.last_insert_rowid(), 1)
            }
            (None, Some(_)) => return Err(PushError::Missing),
            (Some((_, latest)), None) => return Err(PushError::Exists(latest)),
            (Some((_, latest)), Some(base)) if base != latest => return Err(PushError::Stale(latest)),
            (Some((id, latest)), Some(_)) => {
                tx.execute(
                    "UPDATE modpacks SET latest = ?2, updated = ?3, description = COALESCE(?4, description), \
                     readme = COALESCE(?5, readme), icon = COALESCE(?6, icon) WHERE id = ?1",
                    params![id, latest + 1, now, r.description, r.readme, r.icon],
                )?;
                (id, latest + 1)
            }
        };
        tx.execute(
            "INSERT INTO modpack_revisions (modpack_id, revision, definition, changelog, created, created_by) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, revision, r.definition, r.changelog, now, r.created_by],
        )?;
        tx.commit()?;
        Ok(revision)
    }

    pub fn modpack(&self, community: &str, owner: &str, name: &str) -> DbResult<Option<Modpack>> {
        self.conn()
            .query_row(
                &format!("SELECT {MODPACK_COLUMNS} FROM modpacks WHERE community = ?1 AND owner = ?2 AND name = ?3"),
                params![community, owner, name],
                modpack_row,
            )
            .optional()
    }

    pub fn modpack_readme(&self, id: i64) -> DbResult<String> {
        self.conn().query_row("SELECT readme FROM modpacks WHERE id = ?1", [id], |r| r.get(0))
    }

    pub fn set_modpack_readme(&self, id: i64, readme: &str) -> DbResult<()> {
        self.conn().execute("UPDATE modpacks SET readme = ?2 WHERE id = ?1", params![id, readme])?;
        Ok(())
    }

    pub fn set_modpack_icon(&self, id: i64, icon: &str) -> DbResult<()> {
        self.conn().execute("UPDATE modpacks SET icon = ?2 WHERE id = ?1", params![id, icon])?;
        Ok(())
    }

    /// The blobs modpacks use as icons.
    pub fn modpack_icons(&self) -> DbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT DISTINCT icon FROM modpacks WHERE icon != ''")?;
        stmt.query_map([], |r| r.get(0))?.collect()
    }

    /// One page of a community's modpacks whose owner, name or description contains `q`, and how many match.
    pub fn modpacks(
        &self,
        community: &str,
        q: &str,
        sort: ModpackSort,
        offset: usize,
        limit: usize,
    ) -> DbResult<(usize, Vec<Modpack>)> {
        let conn = self.conn();
        let pattern = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        let filter = "community = ?1 AND (owner LIKE ?2 ESCAPE '\\' OR name LIKE ?2 ESCAPE '\\' \
                      OR description LIKE ?2 ESCAPE '\\')";
        let total: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM modpacks WHERE {filter}"),
            params![community, pattern],
            |r| r.get(0),
        )?;
        let order = match sort {
            ModpackSort::Updated => "updated DESC, id DESC",
            ModpackSort::Created => "created DESC, id DESC",
            ModpackSort::Name => "name COLLATE NOCASE, owner COLLATE NOCASE",
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT {MODPACK_COLUMNS} FROM modpacks WHERE {filter} ORDER BY {order} LIMIT ?3 OFFSET ?4"
        ))?;
        let rows = stmt
            .query_map(params![community, pattern, limit as i64, offset as i64], modpack_row)?
            .collect::<Result<_, _>>()?;
        Ok((total as usize, rows))
    }

    pub fn modpack_count(&self, community: &str) -> DbResult<usize> {
        self.conn()
            .query_row("SELECT COUNT(*) FROM modpacks WHERE community = ?1", [community], |r| r.get::<_, i64>(0))
            .map(|n| n as usize)
    }

    /// Every modpack of an owner, in any community.
    pub fn modpacks_of(&self, owner: &str) -> DbResult<Vec<Modpack>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {MODPACK_COLUMNS} FROM modpacks WHERE owner = ?1 ORDER BY community, name COLLATE NOCASE"
        ))?;
        stmt.query_map([owner], modpack_row)?.collect()
    }

    /// Owners of any modpack, in lower case.
    pub fn modpack_owners(&self) -> DbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT DISTINCT lower(owner) FROM modpacks")?;
        stmt.query_map([], |r| r.get(0))?.collect()
    }

    /// The newest revisions first.
    pub fn revisions(&self, modpack_id: i64, offset: usize, limit: usize) -> DbResult<Vec<Revision>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {REVISION_COLUMNS} FROM modpack_revisions WHERE modpack_id = ?1 \
             ORDER BY revision DESC LIMIT ?2 OFFSET ?3"
        ))?;
        stmt.query_map(params![modpack_id, limit as i64, offset as i64], revision_row)?.collect()
    }

    pub fn revision(&self, modpack_id: i64, revision: i64) -> DbResult<Option<Revision>> {
        self.conn()
            .query_row(
                &format!("SELECT {REVISION_COLUMNS} FROM modpack_revisions WHERE modpack_id = ?1 AND revision = ?2"),
                params![modpack_id, revision],
                revision_row,
            )
            .optional()
    }

    /// Every stored definition, for finding the settings files still in use.
    pub fn all_definitions(&self) -> DbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT definition FROM modpack_revisions")?;
        stmt.query_map([], |r| r.get(0))?.collect()
    }

    pub fn delete_modpack(&self, id: i64) -> DbResult<()> {
        self.conn().execute("DELETE FROM modpacks WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Liking twice, or unliking what is not liked, changes nothing.
    pub fn set_like(&self, community: &str, package: &str, user_id: i64, liked: bool) -> DbResult<()> {
        let conn = self.conn();
        if liked {
            conn.execute(
                "INSERT OR IGNORE INTO package_likes (community, package, user_id, created) VALUES (?1, ?2, ?3, ?4)",
                params![community, package, user_id, now()],
            )?;
        } else {
            conn.execute(
                "DELETE FROM package_likes WHERE community = ?1 AND package = ?2 AND user_id = ?3",
                params![community, package, user_id],
            )?;
        }
        Ok(())
    }

    /// Whether `user_id` likes the package, and how many accounts do.
    pub fn likes(&self, community: &str, package: &str, user_id: Option<i64>) -> DbResult<(bool, u64)> {
        self.conn().query_row(
            "SELECT COALESCE(MAX(user_id = ?3), 0), COUNT(*) FROM package_likes WHERE community = ?1 AND package = ?2",
            params![community, package, user_id],
            |r| Ok((r.get(0)?, count(r, 1)?)),
        )
    }

    /// Likes of each liked package of a community, by `Owner-Name`.
    pub fn like_counts(&self, community: &str) -> DbResult<HashMap<String, u64>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT package, COUNT(*) FROM package_likes WHERE community = ?1 GROUP BY package")?;
        stmt.query_map([community], |r| Ok((r.get(0)?, count(r, 1)?)))?.collect()
    }

    /// Likes of each liked package, by `community/Owner-Name` like download counts.
    pub fn all_like_counts(&self) -> DbResult<HashMap<String, u64>> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT community || '/' || package, COUNT(*) FROM package_likes GROUP BY community, package")?;
        stmt.query_map([], |r| Ok((r.get(0)?, count(r, 1)?)))?.collect()
    }
}

fn count(row: &Row, idx: usize) -> rusqlite::Result<u64> {
    row.get::<_, i64>(idx).map(|n| n as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("strata-mod-host.db")).unwrap();
        (dir, db)
    }

    fn account<'a>(username: &'a str, key: &'a str) -> NewAccount<'a> {
        NewAccount {
            username,
            state: UserState::Pending,
            key,
            display: username,
            password_hash: None,
            invite_hash: None,
        }
    }

    #[test]
    fn opens_twice_and_keeps_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("strata-mod-host.db");
        let id = Db::open(&path).unwrap().create_account(&account("alice", "steam:1")).unwrap().id;
        let again = Db::open(&path).unwrap();
        assert_eq!(again.user(id).unwrap().unwrap().username, "alice");
    }

    #[test]
    fn upgrades_a_schema_1_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("strata-mod-host.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(&format!("{SCHEMA} PRAGMA user_version = 1;")).unwrap();
            conn.execute("INSERT INTO users (username, state, created) VALUES ('alice', 'active', 1)", []).unwrap();
            conn.execute("INSERT INTO api_tokens (hash, user_id, name, created) VALUES ('h', 1, 'ci', 1)", []).unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.tokens(1).unwrap()[0].scope, TokenScope::All, "old tokens keep every right");
        assert_eq!(db.token_scope("h").unwrap(), Some(TokenScope::All));
        assert_eq!(db.modpack_count("valheim").unwrap(), 0);
        drop(db);
        assert!(Db::open(&path).is_ok(), "opening again migrates nothing twice");

        Connection::open(&path).unwrap().execute_batch("PRAGMA user_version = 6;").unwrap();
        let err = Db::open(&path).err().unwrap();
        assert!(err.contains("newer Strata Mod Host (schema 6)"), "{err}");
    }

    #[test]
    fn likes_count_each_account_once() {
        let (_dir, db) = db();
        let alice = db.create_account(&account("alice", "steam:1")).unwrap().id;
        let bob = db.create_account(&account("bob", "steam:2")).unwrap().id;
        db.set_like("valheim", "Team-Mod", alice, true).unwrap();
        db.set_like("valheim", "Team-Mod", alice, true).unwrap();
        db.set_like("valheim", "Team-Mod", bob, true).unwrap();
        db.set_like("valheim", "Team-Lib", bob, true).unwrap();
        db.set_like("other", "Team-Mod", bob, true).unwrap();
        assert_eq!(db.likes("valheim", "Team-Mod", Some(alice)).unwrap(), (true, 2));
        assert_eq!(db.likes("valheim", "Team-Lib", Some(alice)).unwrap(), (false, 1));
        assert_eq!(db.likes("valheim", "team-mod", None).unwrap(), (false, 0), "names match exactly");
        assert_eq!(db.like_counts("valheim").unwrap(), HashMap::from([("Team-Mod".into(), 2), ("Team-Lib".into(), 1)]));
        assert_eq!(db.all_like_counts().unwrap()["other/Team-Mod"], 1);

        db.set_like("valheim", "Team-Mod", alice, false).unwrap();
        db.set_like("valheim", "Team-Mod", alice, false).unwrap();
        assert_eq!(db.likes("valheim", "Team-Mod", Some(alice)).unwrap(), (false, 1));
        db.conn().execute("DELETE FROM users WHERE id = ?1", [bob]).unwrap();
        assert!(db.all_like_counts().unwrap().is_empty(), "likes go with their account");
    }

    #[test]
    fn revisions_follow_their_base() {
        let (_dir, db) = db();
        let push = |base, definition| NewRevision {
            community: "valheim",
            owner: "Team",
            name: "Pack",
            base,
            definition,
            changelog: "",
            description: None,
            readme: None,
            icon: None,
            created_by: "alice",
        };
        let first = NewRevision { readme: Some("# Pack"), icon: Some("a1"), ..push(None, "{1}") };
        assert_eq!(db.push_revision(&first).unwrap(), 1);
        assert!(matches!(db.push_revision(&push(None, "{x}")), Err(PushError::Exists(1))));
        assert_eq!(db.push_revision(&NewRevision { description: Some("Hi"), ..push(Some(1), "{2}") }).unwrap(), 2);
        assert!(matches!(db.push_revision(&push(Some(1), "{x}")), Err(PushError::Stale(2))));
        let other = NewRevision { name: "Other", ..push(Some(1), "{x}") };
        assert!(matches!(db.push_revision(&other), Err(PushError::Missing)));

        let pack = db.modpack("valheim", "team", "PACK").unwrap().expect("names match without case");
        assert_eq!((pack.latest, pack.description.as_str(), pack.name.as_str()), (2, "Hi", "Pack"));
        assert_eq!(db.modpack_readme(pack.id).unwrap(), "# Pack", "a push without a README keeps it");
        assert_eq!(pack.icon, "a1", "and one without an icon keeps that");
        let revisions = db.revisions(pack.id, 0, 10).unwrap();
        assert_eq!(revisions.iter().map(|r| r.revision).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(db.revision(pack.id, 1).unwrap().unwrap().definition, "{1}");
        assert_eq!(db.modpacks("valheim", "pac", ModpackSort::Name, 0, 10).unwrap().0, 1);
        assert_eq!(db.modpacks("valheim", "%", ModpackSort::Name, 0, 10).unwrap().0, 0, "LIKE wildcards are literal");
        assert_eq!(db.modpack_owners().unwrap(), ["team"]);
        db.push_revision(&NewRevision { readme: Some(""), icon: Some("b2"), ..push(Some(2), "{3}") }).unwrap();
        assert_eq!(db.modpack_readme(pack.id).unwrap(), "");
        assert_eq!(db.modpack_icons().unwrap(), ["b2"]);
        db.set_modpack_icon(pack.id, "").unwrap();
        assert!(db.modpack_icons().unwrap().is_empty());

        db.delete_modpack(pack.id).unwrap();
        assert!(db.revision(pack.id, 1).unwrap().is_none(), "revisions go with their modpack");
    }

    #[test]
    fn usernames_and_identities_are_unique() {
        let (_dir, db) = db();
        db.create_account(&account("alice", "steam:1")).unwrap();
        let second = db.create_account(&account("Alice", "steam:2")).unwrap();
        assert_eq!(second.username, "Alice2", "names are unique without regard to case");
        assert!(matches!(db.create_account(&account("bob", "steam:1")), Err(CreateError::IdentityTaken)));
        assert!(db.rename(second.id, "ALICE").is_err_and(|e| is_unique_violation(&e)));
        assert!(db.add_identity(second.id, "steam:1", "x").is_err_and(|e| is_unique_violation(&e)));
        assert!(!db.unlink_identity(second.id, "steam:2").unwrap(), "the last identity stays");
    }

    #[test]
    fn invites_are_used_once() {
        let (_dir, db) = db();
        let admin = db.create_account(&account("admin", "steam:9")).unwrap();
        db.create_invite("h1", admin.id, "for bob", now() + 60).unwrap();
        db.create_invite("old", admin.id, "expired", now() - 1).unwrap();
        assert!(db.invite_open("h1").unwrap() && !db.invite_open("old").unwrap());
        let bob = NewAccount { invite_hash: Some("h1"), ..account("bob", "steam:2") };
        db.create_account(&bob).unwrap();
        let carol = NewAccount { invite_hash: Some("h1"), ..account("carol", "steam:3") };
        assert!(matches!(db.create_account(&carol), Err(CreateError::InviteGone)));
        assert!(db.identity("steam:3").unwrap().is_none(), "a failed invite creates nothing");
        let late = NewAccount { invite_hash: Some("old"), ..account("dave", "steam:4") };
        assert!(matches!(db.create_account(&late), Err(CreateError::InviteGone)));
    }

    #[test]
    fn teams_tokens_and_links() {
        let (_dir, db) = db();
        let alice = db.create_account(&account("alice", "steam:1")).unwrap();
        let team = db.create_team("Team", alice.id).unwrap();
        assert!(db.create_team("team", alice.id).is_err_and(|e| is_unique_violation(&e)));
        assert_eq!(db.teams_of(alice.id).unwrap()[0].1, Role::Owner);

        db.create_token(alice.id, "tokhash", "ci").unwrap();
        assert_eq!(db.token_user("tokhash").unwrap().unwrap().id, alice.id);
        assert!(db.tokens(alice.id).unwrap()[0].last_used.is_some());
        assert!(db.token_user("other").unwrap().is_none());

        db.create_email_token("link", alice.id, EmailPurpose::Reset, "a@x.test", now() + 60).unwrap();
        assert!(db.email_token("link", EmailPurpose::Verify).unwrap().is_none(), "purposes do not mix");
        assert!(db.take_email_token("link", EmailPurpose::Reset).unwrap().is_some());
        assert!(db.take_email_token("link", EmailPurpose::Reset).unwrap().is_none());

        db.delete_team(team.id).unwrap();
        assert!(db.teams_of(alice.id).unwrap().is_empty());
    }
}
