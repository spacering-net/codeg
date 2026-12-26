// Only these are called from a page (the launcher, for the back key); the
// rest are the app's own, called from Rust, which no permission gates.
const COMMANDS: &[&str] = &["register_listener", "remove_listener"];

/// The relay regions whose pairing links open the app on iOS: a computer's
/// link is `https://<hostId>.<region>.relay.codeg.app/#pair=…`, and Apple
/// reads the association of `*.<region>.relay.codeg.app` from
/// `<region>.relay.codeg.app` (a wildcard covers one level). A new region
/// needs an app release for its links to open the app. Relays under any
/// other domain, and all of them on Android, open the app with the button on
/// their page (`codeg.app/add`), or are scanned in the app.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const RELAY_REGIONS: &[&str] = &["kr", "jp", "us", "de"];

/// The app's keychain access groups (iOS). Its own comes first: the secrets
/// stored without naming a group stay there, readable by the app alone. The
/// shared one holds only `push.keys`, which the notification service
/// extension reads to decrypt the computers' pushes (`gen/apple/
/// NotificationService`, whose entitlements name the shared group alone).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const KEYCHAIN_GROUPS: &[&str] = &[
    "9L8S788XMV.app.codeg.ios",
    "9L8S788XMV.app.codeg.ios.shared",
];

/// The APNs environment: a build setting of the app's target
/// (`gen/apple/project.yml`: `development` for debug builds, `production`
/// for release ones), which Xcode puts in when it signs the app.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const APS_ENVIRONMENT: &str = "$(CODEG_APS_ENVIRONMENT)";

/// The app's verified App Links on Android (`MainActivity`, where the
/// plugin's `onNewIntent` gets them): codeg.app's `assetlinks.json` names
/// the app, so no other app can take them. Relay pairing links are not
/// among them: an App Link cannot tell by the fragment (`#pair=`), and
/// claiming the relay's pages would take every visit of them away from the
/// browser. The page they open hands them to the app through
/// `codeg.app/add`.
const ANDROID_LINKS: &str = r#"<!-- The answer of a SpaceRing sign-in (`authenticate`). -->
<intent-filter android:autoVerify="true">
    <action android:name="android.intent.action.VIEW" />
    <category android:name="android.intent.category.DEFAULT" />
    <category android:name="android.intent.category.BROWSABLE" />
    <data
        android:scheme="https"
        android:host="codeg.app"
        android:path="/srn/callback" />
</intent-filter>
<!-- A computer's direct-access invitation (`codeg.app/add#d=…`), scanned
     with the phone's camera app or tapped: the app adds the computer. -->
<intent-filter android:autoVerify="true">
    <action android:name="android.intent.action.VIEW" />
    <category android:name="android.intent.category.DEFAULT" />
    <category android:name="android.intent.category.BROWSABLE" />
    <data
        android:scheme="https"
        android:host="codeg.app"
        android:path="/add" />
</intent-filter>"#;

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .ios_path("ios")
        .build();
    declare_links();
}

/// Writes the links the plugin receives (and, on iOS, the app's push and
/// keychain entitlements) into the app's generated projects, so they
/// survive regenerating them (`tauri ios init`, `tauri android
/// init`). Both steps do nothing outside a mobile build by the Tauri CLI,
/// which names the projects, and leave files that already say this alone.
fn declare_links() {
    println!("cargo:rerun-if-env-changed=TAURI_ANDROID_PROJECT_PATH");
    println!("cargo:rerun-if-env-changed=TAURI_IOS_PROJECT_PATH");
    tauri_plugin::mobile::update_android_manifest(
        "CODEG NATIVE PLUGIN",
        "activity",
        ANDROID_LINKS.to_string(),
    )
    .expect("failed to write the app's links into AndroidManifest.xml");
    #[cfg(target_os = "macos")]
    tauri_plugin::mobile::update_entitlements(|entitlements| {
        const KEY: &str = "com.apple.developer.associated-domains";
        let current: Vec<String> = entitlements
            .get(KEY)
            .and_then(plist::Value::as_array)
            .map(|domains| {
                domains
                    .iter()
                    .filter_map(plist::Value::as_string)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let domains: Vec<plist::Value> = associated_domains(&current)
            .into_iter()
            .map(plist::Value::String)
            .collect();
        entitlements.insert(KEY.into(), plist::Value::Array(domains));
        entitlements.insert(
            "aps-environment".into(),
            plist::Value::String(APS_ENVIRONMENT.into()),
        );
        let groups = KEYCHAIN_GROUPS
            .iter()
            .map(|group| plist::Value::String(group.to_string()))
            .collect();
        entitlements.insert("keychain-access-groups".into(), plist::Value::Array(groups));
    })
    .expect("failed to write the app's associated domains into its entitlements");
}

/// The app's associated domains: its Universal Links (`codeg.app`: the
/// sign-in's answer and direct-access invitations; every relay region's
/// pairing links), and the passkeys' `webcredentials:codeg.app`. Other
/// entries already there stay; `applinks:` ones not listed here go.
#[cfg(target_os = "macos")]
fn associated_domains(current: &[String]) -> Vec<String> {
    let mut domains = vec!["applinks:codeg.app".to_string()];
    for region in RELAY_REGIONS {
        domains.push(format!("applinks:*.{region}.relay.codeg.app"));
        domains.push(format!("applinks:{region}.relay.codeg.app"));
    }
    domains.push("webcredentials:codeg.app".to_string());
    for entry in current {
        if !entry.starts_with("applinks:") && !domains.contains(entry) {
            domains.push(entry.clone());
        }
    }
    domains
}
