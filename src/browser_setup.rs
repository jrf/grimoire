//! `grimoire browser install|status|uninstall`: connect the browser extension
//! in one step.
//!
//! Installing does three things:
//!
//! 1. Writes the unpacked extension, which is embedded in this binary, to
//!    `~/.local/share/grimoire/browser-extension/{chrome,firefox}` so the
//!    browser can "Load unpacked" from it. The Chrome manifest carries a
//!    public `key`, which pins the extension ID; Firefox's ID is fixed by
//!    `browser_specific_settings.gecko.id`.
//! 2. Writes a small wrapper script that starts `grimoire browser host` against
//!    the library in use at install time. Browsers start the host without a
//!    shell and append their own arguments (Chrome the caller's origin, Firefox
//!    the manifest path and add-on ID), so they cannot run `grimoire` directly.
//! 3. Writes a native-messaging host manifest into every installed browser that
//!    points at the wrapper and allows only our extension.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::browser_host::HOST_NAME;

/// The Chrome extension's ID, derived from the public `key` in
/// `extension/manifest.chrome.json` (a test checks they agree).
pub const CHROME_EXTENSION_ID: &str = "afhooklkhhcfchdokdenfhhelffoejca";

/// The Firefox add-on ID from `extension/manifest.firefox.json`.
pub const FIREFOX_EXTENSION_ID: &str = "grimoire@jrf.github";

/// Files shared by both bundles, embedded so installing needs no source tree.
const SHARED_FILES: &[(&str, &[u8])] = &[
    (
        "background.js",
        include_bytes!("../extension/background.js"),
    ),
    ("popup.html", include_bytes!("../extension/popup.html")),
    ("popup.css", include_bytes!("../extension/popup.css")),
    ("popup.js", include_bytes!("../extension/popup.js")),
    ("search.html", include_bytes!("../extension/search.html")),
    ("search.js", include_bytes!("../extension/search.js")),
    (
        "icons/icon-16.png",
        include_bytes!("../extension/icons/icon-16.png"),
    ),
    (
        "icons/icon-32.png",
        include_bytes!("../extension/icons/icon-32.png"),
    ),
    (
        "icons/icon-48.png",
        include_bytes!("../extension/icons/icon-48.png"),
    ),
    (
        "icons/icon-128.png",
        include_bytes!("../extension/icons/icon-128.png"),
    ),
];
const CHROME_MANIFEST: &[u8] = include_bytes!("../extension/manifest.chrome.json");
const FIREFOX_MANIFEST: &[u8] = include_bytes!("../extension/manifest.firefox.json");

const WRAPPER_NAME: &str = "grimoire-host.sh";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Chromium,
    Firefox,
}

impl Engine {
    /// Subdirectory of the extension root holding this engine's bundle.
    fn bundle_dir(self) -> &'static str {
        match self {
            Engine::Chromium => "chrome",
            Engine::Firefox => "firefox",
        }
    }

    fn manifest(self) -> &'static [u8] {
        match self {
            Engine::Chromium => CHROME_MANIFEST,
            Engine::Firefox => FIREFOX_MANIFEST,
        }
    }
}

/// A browser that supports native messaging: where it looks for host
/// manifests (per user) and how to tell that it is installed.
struct Browser {
    name: &'static str,
    engine: Engine,
    hosts_dir: PathBuf,
    /// macOS app bundle names; on Linux, executable names on `PATH`.
    apps: &'static [&'static str],
}

fn known_browsers(home: &Path) -> Vec<Browser> {
    let b = |name, engine, hosts_dir: PathBuf, apps| Browser {
        name,
        engine,
        hosts_dir,
        apps,
    };
    use Engine::{Chromium, Firefox};
    if cfg!(target_os = "macos") {
        let support = home.join("Library/Application Support");
        let hosts = |dir: &str| support.join(dir).join("NativeMessagingHosts");
        vec![
            b(
                "Google Chrome",
                Chromium,
                hosts("Google/Chrome"),
                &["Google Chrome.app"],
            ),
            b(
                "Chrome Beta",
                Chromium,
                hosts("Google/Chrome Beta"),
                &["Google Chrome Beta.app"],
            ),
            b("Chromium", Chromium, hosts("Chromium"), &["Chromium.app"]),
            b(
                "Brave",
                Chromium,
                hosts("BraveSoftware/Brave-Browser"),
                &["Brave Browser.app"],
            ),
            b(
                "Microsoft Edge",
                Chromium,
                hosts("Microsoft Edge"),
                &["Microsoft Edge.app"],
            ),
            b("Vivaldi", Chromium, hosts("Vivaldi"), &["Vivaldi.app"]),
            b("Arc", Chromium, hosts("Arc/User Data"), &["Arc.app"]),
            // Firefox on macOS uses the capitalized `NativeMessagingHosts`;
            // the lowercase `native-messaging-hosts` is Linux-only.
            b(
                "Firefox",
                Firefox,
                hosts("Mozilla"),
                &[
                    "Firefox.app",
                    "Firefox Developer Edition.app",
                    "Firefox Nightly.app",
                ],
            ),
        ]
    } else {
        let config = home.join(".config");
        let hosts = |dir: &str| config.join(dir).join("NativeMessagingHosts");
        vec![
            b(
                "Google Chrome",
                Chromium,
                hosts("google-chrome"),
                &["google-chrome", "google-chrome-stable"],
            ),
            b(
                "Chromium",
                Chromium,
                hosts("chromium"),
                &["chromium", "chromium-browser"],
            ),
            b(
                "Brave",
                Chromium,
                hosts("BraveSoftware/Brave-Browser"),
                &["brave", "brave-browser"],
            ),
            b(
                "Microsoft Edge",
                Chromium,
                hosts("microsoft-edge"),
                &["microsoft-edge", "microsoft-edge-stable"],
            ),
            b(
                "Vivaldi",
                Chromium,
                hosts("vivaldi"),
                &["vivaldi", "vivaldi-stable"],
            ),
            b(
                "Firefox",
                Firefox,
                home.join(".mozilla/native-messaging-hosts"),
                &["firefox", "firefox-esr", "firefox-developer-edition"],
            ),
        ]
    }
}

/// Is the browser itself installed? A settings folder is not enough: password
/// managers and other tools write host manifests into every browser's folder.
fn is_installed(browser: &Browser, home: &Path) -> bool {
    if cfg!(target_os = "macos") {
        browser.apps.iter().any(|app| {
            Path::new("/Applications").join(app).is_dir()
                || home.join("Applications").join(app).is_dir()
        })
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        browser
            .apps
            .iter()
            .any(|exe| std::env::split_paths(&path).any(|dir| dir.join(exe).is_file()))
    }
}

fn home() -> Result<PathBuf> {
    dirs::home_dir().context("Could not find the home directory")
}

/// Where the unpacked extensions and the wrapper live. This is the XDG data
/// directory rather than `dirs::data_dir()`, which on macOS is under
/// `~/Library/Application Support` (often a symlink into a dotfiles repo).
fn extension_root(home: &Path) -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    data.join("grimoire").join("browser-extension")
}

fn manifest_path(browser: &Browser) -> PathBuf {
    browser.hosts_dir.join(format!("{HOST_NAME}.json"))
}

// --- Install --------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct InstallReport {
    pub binary: PathBuf,
    pub library: PathBuf,
    pub extension_dir: PathBuf,
    pub wrapper: PathBuf,
    pub browsers: Vec<Connected>,
}

#[derive(Debug, Serialize)]
pub struct Connected {
    pub name: String,
    pub engine: Engine,
    pub manifest: PathBuf,
    /// The unpacked extension to load in this browser.
    pub bundle: PathBuf,
}

pub fn install(binary: &Path, library: &Path) -> Result<InstallReport> {
    let home = home()?;
    let browsers: Vec<Browser> = known_browsers(&home)
        .into_iter()
        .filter(|browser| is_installed(browser, &home))
        .collect();
    if browsers.is_empty() {
        let names: Vec<&str> = known_browsers(&home).iter().map(|b| b.name).collect();
        bail!(
            "No supported browser found (looked for {}).",
            names.join(", ")
        );
    }
    install_to(&extension_root(&home), binary, library, &browsers)
}

fn install_to(
    root: &Path,
    binary: &Path,
    library: &Path,
    browsers: &[Browser],
) -> Result<InstallReport> {
    // Both bundles are small; writing both lets you add the other browser
    // later by just loading it.
    for engine in [Engine::Chromium, Engine::Firefox] {
        write_bundle(&root.join(engine.bundle_dir()), engine)?;
    }

    let wrapper = root.join(WRAPPER_NAME);
    write_executable(&wrapper, &wrapper_script(binary, library))?;

    let mut connected = Vec::new();
    for browser in browsers {
        let manifest = host_manifest(&wrapper, browser.engine);
        let path = manifest_path(browser);
        std::fs::create_dir_all(&browser.hosts_dir)
            .with_context(|| format!("Failed to create {}", browser.hosts_dir.display()))?;
        std::fs::write(&path, serde_json::to_string_pretty(&manifest)? + "\n")
            .with_context(|| format!("Failed to write {}", path.display()))?;
        connected.push(Connected {
            name: browser.name.to_string(),
            engine: browser.engine,
            manifest: path,
            bundle: root.join(browser.engine.bundle_dir()),
        });
    }

    Ok(InstallReport {
        binary: binary.to_path_buf(),
        library: library.to_path_buf(),
        extension_dir: root.to_path_buf(),
        wrapper,
        browsers: connected,
    })
}

fn write_bundle(dir: &Path, engine: Engine) -> Result<()> {
    let files = SHARED_FILES
        .iter()
        .copied()
        .chain([("manifest.json", engine.manifest())]);
    for (name, bytes) in files {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create {}", parent.display()))?;
        }
        std::fs::write(&path, bytes)
            .with_context(|| format!("Failed to write {}", path.display()))?;
    }
    Ok(())
}

fn write_executable(path: &Path, contents: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    std::fs::write(path, contents)
        .with_context(|| format!("Failed to write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("Failed to make {} executable", path.display()))?;
    }
    Ok(())
}

fn host_manifest(wrapper: &Path, engine: Engine) -> Value {
    let mut manifest = json!({
        "name": HOST_NAME,
        "description": "Grimoire scholarly library",
        "path": wrapper.display().to_string(),
        "type": "stdio",
    });
    match engine {
        Engine::Chromium => {
            manifest["allowed_origins"] =
                json!([format!("chrome-extension://{CHROME_EXTENSION_ID}/")]);
        }
        Engine::Firefox => {
            manifest["allowed_extensions"] = json!([FIREFOX_EXTENSION_ID]);
        }
    }
    manifest
}

/// The wrapper pins the library through `GRIM_LIBRARY`, which takes precedence
/// over the config file, and passes the browser's arguments to the host, which
/// ignores them. The comment lines are read back by `status`.
fn wrapper_script(binary: &Path, library: &Path) -> String {
    format!(
        "#!/bin/sh\n\
         # Started by the browser for the Grimoire extension.\n\
         # Written by `grimoire browser install`; run it again to change these.\n\
         # grimoire: {binary}\n\
         # library: {library}\n\
         GRIM_LIBRARY={library_q} exec {binary_q} browser host \"$@\"\n",
        binary = binary.display(),
        library = library.display(),
        binary_q = shell_quote(&binary.display().to_string()),
        library_q = shell_quote(&library.display().to_string()),
    )
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The binary and library recorded in a wrapper script's comments.
fn wrapper_targets(script: &str) -> (Option<PathBuf>, Option<PathBuf>) {
    let field = |prefix: &str| {
        script
            .lines()
            .find_map(|line| line.strip_prefix(prefix))
            .map(PathBuf::from)
    };
    (field("# grimoire: "), field("# library: "))
}

// --- Status ---------------------------------------------------------------

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Connected,
    NotConnected,
    Broken,
}

#[derive(Debug, Serialize)]
pub struct BrowserStatus {
    pub name: String,
    pub engine: Engine,
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// The connection state of every installed browser.
pub fn status() -> Result<Vec<BrowserStatus>> {
    let home = home()?;
    let browsers: Vec<Browser> = known_browsers(&home)
        .into_iter()
        .filter(|browser| is_installed(browser, &home))
        .collect();
    Ok(browsers.iter().map(browser_status).collect())
}

fn browser_status(browser: &Browser) -> BrowserStatus {
    let mut status = BrowserStatus {
        name: browser.name.to_string(),
        engine: browser.engine,
        state: State::NotConnected,
        library: None,
        problem: None,
    };
    let Ok(text) = std::fs::read_to_string(manifest_path(browser)) else {
        return status;
    };
    match check_manifest(&text, browser.engine) {
        Ok(library) => {
            status.state = State::Connected;
            status.library = Some(library);
        }
        Err(problem) => {
            status.state = State::Broken;
            status.problem = Some(problem);
        }
    }
    status
}

/// Follow a host manifest to the library it serves, or say what is wrong.
fn check_manifest(text: &str, engine: Engine) -> std::result::Result<PathBuf, String> {
    let manifest: Value =
        serde_json::from_str(text).map_err(|error| format!("unreadable manifest: {error}"))?;
    let allowed = match engine {
        Engine::Chromium => &manifest["allowed_origins"],
        Engine::Firefox => &manifest["allowed_extensions"],
    };
    let expected = match engine {
        Engine::Chromium => format!("chrome-extension://{CHROME_EXTENSION_ID}/"),
        Engine::Firefox => FIREFOX_EXTENSION_ID.to_string(),
    };
    let allows_us = allowed
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(expected.as_str())));
    if !allows_us {
        return Err("the manifest does not allow this extension".into());
    }
    let wrapper = manifest["path"]
        .as_str()
        .map(PathBuf::from)
        .ok_or("the manifest has no host path")?;
    let script = std::fs::read_to_string(&wrapper)
        .map_err(|_| format!("host script {} is missing", wrapper.display()))?;
    let (binary, library) = wrapper_targets(&script);
    let binary = binary.ok_or("the host script does not name grimoire")?;
    if !binary.is_file() {
        return Err(format!("grimoire is no longer at {}", binary.display()));
    }
    library.ok_or_else(|| "the host script does not name a library".into())
}

// --- Uninstall ------------------------------------------------------------

/// Remove the host manifest from every known browser, installed or not, so
/// nothing is left behind. Returns the names of browsers that were connected.
/// The extension files stay so a loaded extension does not vanish mid-session.
pub fn uninstall() -> Result<Vec<String>> {
    uninstall_from(&known_browsers(&home()?))
}

fn uninstall_from(browsers: &[Browser]) -> Result<Vec<String>> {
    let mut removed = Vec::new();
    for browser in browsers {
        let path = manifest_path(browser);
        if path.exists() {
            std::fs::remove_file(&path)
                .with_context(|| format!("Failed to remove {}", path.display()))?;
            removed.push(browser.name.to_string());
        }
    }
    Ok(removed)
}

pub fn extension_dir() -> Result<PathBuf> {
    Ok(extension_root(&home()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes).unwrap()
    }

    #[test]
    fn chrome_extension_id_matches_the_manifest_key() {
        use base64::Engine as _;
        let key = base64::engine::general_purpose::STANDARD
            .decode(manifest(CHROME_MANIFEST)["key"].as_str().unwrap())
            .unwrap();
        // Chrome's ID: the first 16 bytes of SHA-256(key), hex digits 0-f
        // written as the letters a-p.
        let digest = <sha2::Sha256 as sha2::Digest>::digest(&key);
        let id: String = digest[..16]
            .iter()
            .flat_map(|byte| [byte >> 4, byte & 0xf])
            .map(|nibble| (b'a' + nibble) as char)
            .collect();
        assert_eq!(id, CHROME_EXTENSION_ID);
    }

    #[test]
    fn firefox_id_matches_the_manifest() {
        assert_eq!(
            manifest(FIREFOX_MANIFEST)["browser_specific_settings"]["gecko"]["id"],
            json!(FIREFOX_EXTENSION_ID)
        );
    }

    #[test]
    fn both_manifests_describe_the_same_extension() {
        let chrome = manifest(CHROME_MANIFEST);
        let firefox = manifest(FIREFOX_MANIFEST);
        for field in ["name", "version", "permissions", "commands", "action"] {
            assert_eq!(chrome[field], firefox[field], "{field} differs");
        }
        assert_eq!(chrome["version"], json!(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn host_name_matches_the_extension() {
        let js = std::str::from_utf8(include_bytes!("../extension/background.js")).unwrap();
        assert!(js.contains(&format!("const HOST = \"{HOST_NAME}\";")));
    }

    #[test]
    fn every_file_the_manifests_reference_is_bundled() {
        let bundled: Vec<&str> = SHARED_FILES.iter().map(|(name, _)| *name).collect();
        for bytes in [CHROME_MANIFEST, FIREFOX_MANIFEST] {
            let m = manifest(bytes);
            let mut referenced = vec![m["action"]["default_popup"].as_str().unwrap()];
            referenced.extend(
                m["icons"]
                    .as_object()
                    .unwrap()
                    .values()
                    .map(|v| v.as_str().unwrap()),
            );
            referenced.extend(
                m["action"]["default_icon"]
                    .as_object()
                    .unwrap()
                    .values()
                    .map(|v| v.as_str().unwrap()),
            );
            if let Some(worker) = m["background"]["service_worker"].as_str() {
                referenced.push(worker);
            }
            if let Some(scripts) = m["background"]["scripts"].as_array() {
                referenced.extend(scripts.iter().map(|v| v.as_str().unwrap()));
            }
            for file in referenced {
                assert!(bundled.contains(&file), "{file} is not bundled");
            }
        }
    }

    #[test]
    fn every_file_the_pages_load_is_bundled() {
        let bundled: Vec<&str> = SHARED_FILES.iter().map(|(name, _)| *name).collect();
        let pages: [(&str, &[u8], usize); 2] = [
            // The stylesheet, the script, the header icon, and the Search link.
            ("popup.html", include_bytes!("../extension/popup.html"), 4),
            // The stylesheet, the script, the header icon, and the Back link.
            ("search.html", include_bytes!("../extension/search.html"), 4),
        ];
        for (page, bytes, expected) in pages {
            assert!(bundled.contains(&page), "{page} is not bundled");
            let html = std::str::from_utf8(bytes).unwrap();
            let mut found = 0;
            for attribute in ["src=\"", "href=\""] {
                for (start, _) in html.match_indices(attribute) {
                    let rest = &html[start + attribute.len()..];
                    let file = &rest[..rest.find('"').unwrap()];
                    assert!(
                        bundled.contains(&file),
                        "{page} loads {file}, which is not bundled"
                    );
                    found += 1;
                }
            }
            assert_eq!(found, expected, "{page}");
        }
    }

    #[test]
    fn pages_cannot_send_add_through_the_passthrough() {
        // Pages may pass requests through the background script to the host;
        // `add` stays behind its own message so the URL is always resolved.
        let background = std::str::from_utf8(include_bytes!("../extension/background.js")).unwrap();
        assert!(
            background.contains(r#"new Set(["lookup", "search", "open_pdf", "update", "remove"])"#)
        );
    }

    #[test]
    fn both_manifests_search_from_the_address_bar() {
        for bytes in [CHROME_MANIFEST, FIREFOX_MANIFEST] {
            assert_eq!(manifest(bytes)["omnibox"]["keyword"], json!("g"));
        }
    }

    #[test]
    fn icons_are_the_size_the_manifests_claim() {
        let m = manifest(CHROME_MANIFEST);
        for (size, path) in m["icons"].as_object().unwrap() {
            let (_, png) = SHARED_FILES
                .iter()
                .find(|(name, _)| *name == path.as_str().unwrap())
                .unwrap();
            // PNG signature, then the IHDR chunk: width and height are
            // big-endian u32s at bytes 16..20 and 20..24.
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "{path} is not a PNG");
            let width = u32::from_be_bytes(png[16..20].try_into().unwrap());
            let height = u32::from_be_bytes(png[20..24].try_into().unwrap());
            let size: u32 = size.parse().unwrap();
            assert_eq!((width, height), (size, size), "{path}");
        }
    }

    #[test]
    fn wrapper_quotes_paths_and_records_them() {
        let binary = Path::new("/opt/it's here/grimoire");
        let library = Path::new("/home/ada/My Papers");
        let script = wrapper_script(binary, library);
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains(
            "GRIM_LIBRARY='/home/ada/My Papers' exec '/opt/it'\\''s here/grimoire' browser host \"$@\"\n"
        ));
        assert_eq!(
            wrapper_targets(&script),
            (Some(binary.to_path_buf()), Some(library.to_path_buf()))
        );
    }

    fn fake_browsers(root: &Path) -> Vec<Browser> {
        vec![
            Browser {
                name: "Synthetic Chrome",
                engine: Engine::Chromium,
                hosts_dir: root.join("chrome/NativeMessagingHosts"),
                apps: &[],
            },
            Browser {
                name: "Synthetic Firefox",
                engine: Engine::Firefox,
                hosts_dir: root.join("mozilla/NativeMessagingHosts"),
                apps: &[],
            },
        ]
    }

    #[test]
    fn install_status_and_uninstall_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("share/grimoire/browser-extension");
        let binary = temp.path().join("bin/grimoire");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, "").unwrap();
        let library = temp.path().join("papers");
        let browsers = fake_browsers(temp.path());

        assert!(
            browsers
                .iter()
                .all(|b| browser_status(b).state == State::NotConnected)
        );

        let report = install_to(&root, &binary, &library, &browsers).unwrap();
        assert_eq!(report.browsers.len(), 2);

        // Each engine gets its own complete bundle.
        for engine in [Engine::Chromium, Engine::Firefox] {
            let bundle = root.join(engine.bundle_dir());
            assert_eq!(
                std::fs::read(bundle.join("manifest.json")).unwrap(),
                engine.manifest()
            );
            for (name, bytes) in SHARED_FILES {
                assert_eq!(&std::fs::read(bundle.join(name)).unwrap(), bytes);
            }
        }

        // Manifests point at the wrapper and allow only our extension.
        let chrome: Value =
            serde_json::from_str(&std::fs::read_to_string(manifest_path(&browsers[0])).unwrap())
                .unwrap();
        assert_eq!(chrome["name"], json!(HOST_NAME));
        assert_eq!(chrome["type"], json!("stdio"));
        assert_eq!(chrome["path"], json!(report.wrapper.display().to_string()));
        assert_eq!(
            chrome["allowed_origins"],
            json!([format!("chrome-extension://{CHROME_EXTENSION_ID}/")])
        );
        assert!(chrome.get("allowed_extensions").is_none());
        let firefox: Value =
            serde_json::from_str(&std::fs::read_to_string(manifest_path(&browsers[1])).unwrap())
                .unwrap();
        assert_eq!(firefox["allowed_extensions"], json!([FIREFOX_EXTENSION_ID]));
        assert!(firefox.get("allowed_origins").is_none());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&report.wrapper)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "wrapper is not executable");
        }

        for browser in &browsers {
            let status = browser_status(browser);
            assert_eq!(status.state, State::Connected, "{status:?}");
            assert_eq!(status.library.as_deref(), Some(library.as_path()));
        }

        // A moved binary is reported, not silently "connected".
        std::fs::remove_file(&binary).unwrap();
        let status = browser_status(&browsers[0]);
        assert_eq!(status.state, State::Broken);
        assert!(status.problem.unwrap().contains("no longer at"));

        // Another extension's manifest under our host name is broken, too.
        std::fs::write(
            manifest_path(&browsers[1]),
            r#"{"path": "/x", "allowed_extensions": ["other@example.org"]}"#,
        )
        .unwrap();
        assert_eq!(browser_status(&browsers[1]).state, State::Broken);

        assert_eq!(
            uninstall_from(&browsers).unwrap(),
            ["Synthetic Chrome", "Synthetic Firefox"]
        );
        assert!(
            browsers
                .iter()
                .all(|b| browser_status(b).state == State::NotConnected)
        );
        assert!(uninstall_from(&browsers).unwrap().is_empty());
        // The extension files stay for a browser that still has them loaded.
        assert!(root.join("chrome/manifest.json").is_file());
    }

    #[test]
    fn firefox_on_macos_uses_the_capitalized_hosts_directory() {
        let browsers = known_browsers(Path::new("/home/ada"));
        let firefox = browsers
            .iter()
            .find(|b| b.engine == Engine::Firefox)
            .unwrap();
        let expected = if cfg!(target_os = "macos") {
            "/home/ada/Library/Application Support/Mozilla/NativeMessagingHosts"
        } else {
            "/home/ada/.mozilla/native-messaging-hosts"
        };
        assert_eq!(firefox.hosts_dir, Path::new(expected));
    }
}
