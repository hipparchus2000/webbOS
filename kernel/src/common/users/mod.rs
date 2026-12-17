//! User Management System
//!
//! Multi-user support for WebbOS with authentication and permissions.

use alloc::string::String;
use alloc::vec::Vec;
use alloc::format;
use alloc::collections::BTreeMap;
use spin::Mutex;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use lazy_static::lazy_static;

use crate::println;
use crate::crypto::sha256;

/// On-disk user database (TK2-08): one line per user, `:`-separated —
/// `id:username:hex-password-hash:is_admin:is_active:home:shell:group-ids`.
/// Read at boot in `init()` (the boot disk is mounted before then) and
/// rewritten after every mutation, so users created in User Manager
/// survive a reboot. Before this fix the user list was in-memory only.
const USERS_FILE: &str = "/users.txt";

/// Session privilege mirrors (atomics, so the boot-disk write
/// policy can ask without taking USER_MANAGER — save_to_disk runs
/// with that lock held). Updated on login/logout/setup.
static SESSION_LOGGED_IN: AtomicBool = AtomicBool::new(false);
static SESSION_IS_ADMIN: AtomicBool = AtomicBool::new(false);
static SESSION_USER_ID: AtomicU32 = AtomicU32::new(0);

fn note_session(user: Option<&User>) {
    match user {
        Some(u) => {
            SESSION_USER_ID.store(u.id, Ordering::Relaxed);
            SESSION_IS_ADMIN.store(u.is_admin, Ordering::Relaxed);
            SESSION_LOGGED_IN.store(true, Ordering::Relaxed);
        }
        None => {
            SESSION_LOGGED_IN.store(false, Ordering::Relaxed);
            SESSION_IS_ADMIN.store(false, Ordering::Relaxed);
            SESSION_USER_ID.store(0, Ordering::Relaxed);
        }
    }
}

/// True when a non-admin user is logged in (write-policy input).
pub fn session_is_normal_user() -> bool {
    SESSION_LOGGED_IN.load(Ordering::Relaxed)
        && !SESSION_IS_ADMIN.load(Ordering::Relaxed)
}

/// True when user management is allowed: admin session, or no
/// session at all (first-boot setup / serial console).
pub fn session_can_administer() -> bool {
    !SESSION_LOGGED_IN.load(Ordering::Relaxed)
        || SESSION_IS_ADMIN.load(Ordering::Relaxed)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Option<[u8; 32]> {
    let bytes = s.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let nibble = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = (nibble(bytes[i * 2])? << 4) | nibble(bytes[i * 2 + 1])?;
    }
    Some(out)
}

/// User ID type
pub type UserId = u32;

/// Group ID type
pub type GroupId = u32;

/// User account
#[derive(Debug, Clone)]
pub struct User {
    pub id: UserId,
    pub username: String,
    pub password_hash: [u8; 32], // SHA-256 hash
    pub home_directory: String,
    pub shell: String,
    pub groups: Vec<GroupId>,
    pub is_admin: bool,
    pub is_active: bool,
}

/// User group
#[derive(Debug, Clone)]
pub struct Group {
    pub id: GroupId,
    pub name: String,
    pub members: Vec<UserId>,
}

/// Session for logged-in user
#[derive(Debug, Clone)]
pub struct Session {
    pub session_id: u64,
    pub user_id: UserId,
    pub start_time: u64, // Unix timestamp
}

/// User manager
pub struct UserManager {
    users: BTreeMap<UserId, User>,
    groups: BTreeMap<GroupId, Group>,
    sessions: BTreeMap<u64, Session>,
    next_user_id: UserId,
    next_group_id: GroupId,
    next_session_id: u64,
    current_user: Option<UserId>,
}

impl UserManager {
    /// Create new user manager
    fn new() -> Self {
        let mut manager = Self {
            users: BTreeMap::new(),
            groups: BTreeMap::new(),
            sessions: BTreeMap::new(),
            next_user_id: 1000,
            next_group_id: 1000,
            next_session_id: 1,
            current_user: None,
        };
        
        // Create default admin user
        manager.create_user_internal(
            "admin",
            "admin",
            "/home/admin",
            "/bin/shell",
            true,
        );
        
        // Create default regular user
        manager.create_user_internal(
            "user",
            "user",
            "/home/user",
            "/bin/shell",
            false,
        );
        
        manager
    }
    
    /// Create a new user (internal)
    fn create_user_internal(
        &mut self,
        username: &str,
        password: &str,
        home: &str,
        shell: &str,
        is_admin: bool,
    ) -> UserId {
        let id = self.next_user_id;
        self.next_user_id += 1;
        
        let password_hash = hash_password(password);
        
        let user = User {
            id,
            username: String::from(username),
            password_hash,
            home_directory: String::from(home),
            shell: String::from(shell),
            groups: Vec::new(),
            is_admin,
            is_active: true,
        };
        
        self.users.insert(id, user);
        id
    }
    
    /// Create a new user (public API)
    pub fn create_user(
        &mut self,
        username: &str,
        password: &str,
        is_admin: bool,
    ) -> Result<UserId, UserError> {
        // Check if username already exists
        if self.find_user_by_name(username).is_some() {
            return Err(UserError::UsernameExists);
        }
        
        // Validate username
        if username.is_empty() || username.len() > 32 {
            return Err(UserError::InvalidUsername);
        }
        // ':' and newlines are field/line separators in the on-disk
        // user database (TK2-08), so they cannot appear in a username.
        if username.contains(':') || username.contains('\n') {
            return Err(UserError::InvalidUsername);
        }
        
        // Validate password
        if password.len() < 4 {
            return Err(UserError::WeakPassword);
        }
        
        let home = format!("/home/{}", username);
        let id = self.create_user_internal(username, password, &home, "/bin/shell", is_admin);
        self.save_to_disk();

        println!("[users] Created user '{}' with ID {}", username, id);
        Ok(id)
    }

    /// Serialise the whole user list to the on-disk database.
    /// Best-effort: a failed write is logged, the in-memory change stands.
    fn save_to_disk(&self) {
        let mut text = String::new();
        for user in self.users.values() {
            let groups: Vec<String> = user.groups.iter().map(|g| format!("{}", g)).collect();
            text.push_str(&format!(
                "{}:{}:{}:{}:{}:{}:{}:{}\n",
                user.id,
                user.username,
                hex_encode(&user.password_hash),
                if user.is_admin { 1 } else { 0 },
                if user.is_active { 1 } else { 0 },
                user.home_directory,
                user.shell,
                groups.join(","),
            ));
        }
        let _sys = crate::fs::boot_disk::as_caller(
            crate::fs::boot_disk::WriteCaller::System,
        );
        if crate::fs::boot_disk::write_file(USERS_FILE, text.as_bytes()) {
            println!("[users] Saved {} users to {}", self.users.len(), USERS_FILE);
        } else {
            println!("[users] WARNING: could not save users to {}", USERS_FILE);
        }
    }

    /// Load the user list from the on-disk database, replacing the
    /// in-memory defaults. Returns true if at least one valid user was
    /// loaded. Corrupt lines are skipped; an empty/missing file leaves
    /// the defaults in place.
    fn load_from_disk(&mut self) -> bool {
        let Some(data) = crate::fs::boot_disk::read_file(USERS_FILE) else {
            return false;
        };
        let Ok(text) = core::str::from_utf8(&data) else {
            println!("[users] WARNING: {} is not valid UTF-8, ignoring", USERS_FILE);
            return false;
        };
        let mut loaded: BTreeMap<UserId, User> = BTreeMap::new();
        let mut next_id: UserId = 1000;
        for line in text.lines() {
            let line = line.trim_end();
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() != 8 {
                println!("[users] WARNING: skipping malformed user line: {}", line);
                continue;
            }
            let Ok(id) = parts[0].parse::<UserId>() else {
                println!("[users] WARNING: skipping user line with bad id: {}", line);
                continue;
            };
            let Some(password_hash) = hex_decode(parts[2]) else {
                println!("[users] WARNING: skipping user line with bad hash: {}", line);
                continue;
            };
            let groups: Vec<GroupId> = parts[7]
                .split(',')
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.parse::<GroupId>().ok())
                .collect();
            loaded.insert(id, User {
                id,
                username: String::from(parts[1]),
                password_hash,
                home_directory: String::from(parts[5]),
                shell: String::from(parts[6]),
                groups,
                is_admin: parts[3] == "1",
                is_active: parts[4] == "1",
            });
            if id >= next_id {
                next_id = id + 1;
            }
        }
        if loaded.is_empty() {
            return false;
        }
        self.users = loaded;
        self.next_user_id = next_id;
        println!("[users] Loaded {} users from {}", self.users.len(), USERS_FILE);
        true
    }
    
    /// Authenticate user
    pub fn authenticate(&mut self, username: &str, password: &str) -> Option<UserId> {
        let password_hash = hash_password(password);
        
        for (id, user) in &self.users {
            if user.username == username 
                && user.password_hash == password_hash
                && user.is_active {
                return Some(*id);
            }
        }
        
        None
    }
    
    /// Login user and create session
    pub fn login(&mut self, username: &str, password: &str) -> Option<u64> {
        if let Some(user_id) = self.authenticate(username, password) {
            let session_id = self.next_session_id;
            self.next_session_id += 1;
            
            let session = Session {
                session_id,
                user_id,
                start_time: get_current_time(),
            };
            
            self.sessions.insert(session_id, session);
            self.current_user = Some(user_id);
            note_session(self.users.get(&user_id));
            
            println!("[users] User '{}' logged in (session {})", username, session_id);
            Some(session_id)
        } else {
            None
        }
    }
    
    /// Logout user
    pub fn logout(&mut self, session_id: u64) -> bool {
        if let Some(session) = self.sessions.remove(&session_id) {
            if let Some(user) = self.users.get(&session.user_id) {
                println!("[users] User '{}' logged out", user.username);
            }
            
            if self.sessions.is_empty() {
                self.current_user = None;
                note_session(None);
            }
            
            true
        } else {
            false
        }
    }
    
    /// Get current user
    pub fn current_user(&self) -> Option<&User> {
        self.current_user.and_then(|id| self.users.get(&id))
    }
    
    /// Get user by ID
    pub fn get_user(&self, id: UserId) -> Option<&User> {
        self.users.get(&id)
    }
    
    /// Find user by name
    pub fn find_user_by_name(&self, username: &str) -> Option<&User> {
        self.users.values().find(|u| u.username == username)
    }
    
    /// Get all users
    pub fn list_users(&self) -> Vec<&User> {
        self.users.values().collect()
    }
    
    /// Change password
    pub fn change_password(&mut self, user_id: UserId, new_password: &str) -> Result<(), UserError> {
        if new_password.len() < 4 {
            return Err(UserError::WeakPassword);
        }
        
        if let Some(user) = self.users.get_mut(&user_id) {
            user.password_hash = hash_password(new_password);
            println!("[users] Password changed for user '{}'", user.username);
            self.save_to_disk();
            Ok(())
        } else {
            Err(UserError::UserNotFound)
        }
    }
    
    /// Delete user
    pub fn delete_user(&mut self, user_id: UserId) -> Result<(), UserError> {
        // Prevent deleting the last admin
        if let Some(user) = self.users.get(&user_id) {
            if user.is_admin {
                let admin_count = self.users.values().filter(|u| u.is_admin).count();
                if admin_count <= 1 {
                    return Err(UserError::CannotDeleteLastAdmin);
                }
            }
        }
        
        if let Some(user) = self.users.remove(&user_id) {
            // End all sessions for this user
            self.sessions.retain(|_, s| s.user_id != user_id);
            println!("[users] Deleted user '{}'", user.username);
            self.save_to_disk();
            Ok(())
        } else {
            Err(UserError::UserNotFound)
        }
    }
    
    /// Set user active/inactive
    pub fn set_user_admin(&mut self, user_id: UserId, admin: bool) -> Result<(), UserError> {
        if !admin {
            if let Some(user) = self.users.get(&user_id) {
                if user.is_admin && self.users.values().filter(|u| u.is_admin).count() <= 1 {
                    return Err(UserError::CannotDeleteLastAdmin);
                }
            }
        }
        match self.users.get_mut(&user_id) {
            Some(user) => { user.is_admin = admin; self.save_to_disk(); Ok(()) }
            None => Err(UserError::UserNotFound),
        }
    }

    pub fn set_user_active(&mut self, user_id: UserId, active: bool) -> Result<(), UserError> {
        if let Some(user) = self.users.get_mut(&user_id) {
            user.is_active = active;
            println!("[users] User '{}' {}", user.username,
                if active { "activated" } else { "deactivated" });
            self.save_to_disk();
            Ok(())
        } else {
            Err(UserError::UserNotFound)
        }
    }
    
    /// Get active sessions
    pub fn list_sessions(&self) -> Vec<&Session> {
        self.sessions.values().collect()
    }
    
    /// Get session info
    pub fn get_session(&self, session_id: u64) -> Option<&Session> {
        self.sessions.get(&session_id)
    }
}

/// User errors
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserError {
    UserNotFound,
    UsernameExists,
    InvalidUsername,
    WeakPassword,
    CannotDeleteLastAdmin,
    NotAuthenticated,
    PermissionDenied,
}

// Global user manager
lazy_static! {
    static ref USER_MANAGER: Mutex<UserManager> = Mutex::new(UserManager::new());
}

/// Hash password using SHA-256
fn hash_password(password: &str) -> [u8; 32] {
    let mut hasher = sha256::Sha256::new();
    hasher.update(password.as_bytes());
    // Add a simple salt
    hasher.update(b"WebbOS");
    hasher.finalize()
}

/// Get current time (placeholder)
fn get_current_time() -> u64 {
    // TODO: Implement real time
    0
}

/// Initialize user system
pub fn init() {
    println!("[users] Initializing user management system...");

    // TK2-08: load the persisted user list (the boot disk is mounted
    // before this runs). On a first boot there is no file yet, so the
    // built-in admin/user defaults stand; the file is written on the
    // first mutation after that.
    let mut manager = USER_MANAGER.lock();
    manager.load_from_disk();
    println!("[users] {} users configured", manager.users.len());
    
    // List default users
    for user in manager.list_users() {
        println!("[users]   - {} ({})", 
            user.username,
            if user.is_admin { "admin" } else { "user" }
        );
    }
}

/// Login user
pub fn login(username: &str, password: &str) -> Option<u64> {
    USER_MANAGER.lock().login(username, password)
}

/// Logout user
pub fn logout(session_id: u64) -> bool {
    USER_MANAGER.lock().logout(session_id)
}

/// Get current user
pub fn current_user() -> Option<User> {
    USER_MANAGER.lock().current_user().cloned()
}

/// Create new user (requires admin)
pub fn create_user(username: &str, password: &str, is_admin: bool) -> Result<UserId, UserError> {
    if !session_can_administer() {
        println!("[users] BLOCKED create_user by normal user");
        return Err(UserError::PermissionDenied);
    }
    USER_MANAGER.lock().create_user(username, password, is_admin)
}

/// List all users
pub fn list_users() -> Vec<User> {
    USER_MANAGER.lock().list_users().into_iter().cloned().collect()
}

/// Delete user
pub fn delete_user(user_id: UserId) -> Result<(), UserError> {
    if !session_can_administer() {
        println!("[users] BLOCKED delete_user by normal user");
        return Err(UserError::PermissionDenied);
    }
    USER_MANAGER.lock().delete_user(user_id)
}

/// Activate / deactivate a user (Stage 11, User Manager window)
pub fn set_user_admin(user_id: UserId, admin: bool) -> Result<(), UserError> {
    if !session_can_administer() {
        println!("[users] BLOCKED set_user_admin by normal user");
        return Err(UserError::PermissionDenied);
    }
    let r = USER_MANAGER.lock().set_user_admin(user_id, admin);
    if r.is_ok() && SESSION_USER_ID.load(Ordering::Relaxed) == user_id {
        SESSION_IS_ADMIN.store(admin, Ordering::Relaxed);
    }
    r
}
pub fn set_user_active(user_id: UserId, active: bool) -> Result<(), UserError> {
    if !session_can_administer() {
        println!("[users] BLOCKED set_user_active by normal user");
        return Err(UserError::PermissionDenied);
    }
    USER_MANAGER.lock().set_user_active(user_id, active)
}

/// Change password
pub fn change_password(user_id: UserId, new_password: &str) -> Result<(), UserError> {
    // Own password, or an admin/setup session.
    if !session_can_administer()
        && SESSION_USER_ID.load(Ordering::Relaxed) != user_id
    {
        println!("[users] BLOCKED change_password for another user");
        return Err(UserError::PermissionDenied);
    }
    USER_MANAGER.lock().change_password(user_id, new_password)
}

/// First-boot setup (Stage 75): replace ALL accounts — including the
/// built-in `admin`/`user` defaults — with a single admin account,
/// and persist. This is what makes the well-known default passwords
/// stop working on an installed system. Sessions are dropped too.
pub fn replace_all_with_admin(username: &str, password: &str) -> Result<UserId, UserError> {
    if username.is_empty() || username.len() > 32
        || username.contains(':') || username.contains('\n')
    {
        return Err(UserError::InvalidUsername);
    }
    if password.len() < 4 {
        return Err(UserError::WeakPassword);
    }
    let mut manager = USER_MANAGER.lock();
    manager.users.clear();
    manager.sessions.clear();
    manager.current_user = None;
    note_session(None);
    manager.next_user_id = 1000;
    let home = format!("/home/{}", username);
    let id = manager.create_user_internal(username, password, &home, "/bin/shell", true);
    manager.save_to_disk();
    println!("[users] First-boot admin '{}' created (ID {}); default accounts removed", username, id);
    Ok(id)
}

/// Print user info
pub fn print_users() {
    println!("\nUser Accounts:");
    println!("{:<6} {:<16} {:<10} {:<12} {}", "ID", "Username", "Type", "Status", "Home");
    println!("{:-<70}", "");
    
    for user in list_users() {
        println!("{:<6} {:<16} {:<10} {:<12} {}",
            user.id,
            user.username,
            if user.is_admin { "admin" } else { "user" },
            if user.is_active { "active" } else { "inactive" },
            user.home_directory
        );
    }
}

/// Print sessions
pub fn print_sessions() {
    let manager = USER_MANAGER.lock();
    let sessions = manager.list_sessions();
    
    println!("\nActive Sessions:");
    println!("{:<12} {:<8} {:<16} {}", "Session ID", "User ID", "Username", "Start Time");
    println!("{:-<60}", "");
    
    for session in sessions {
        if let Some(user) = manager.get_user(session.user_id) {
            println!("{:<12} {:<8} {:<16} {}",
                session.session_id,
                session.user_id,
                user.username,
                session.start_time
            );
        }
    }
}
