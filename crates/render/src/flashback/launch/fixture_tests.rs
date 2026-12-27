//! Resolves synthetic launcher installations for both platforms.

use super::*;

const MAC: Platform = Platform { os: Os::MacOs, arm64: true };
const WINDOWS: Platform = Platform { os: Os::Windows, arm64: false };

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn assets(root: &Path) {
    write(&root.join("assets/indexes/34.json"), r#"{"objects":{"a":{"hash":"abcd","size":1}}}"#);
    write(&root.join("assets/objects/ab/abcd"), "x");
}

fn vanilla(root: &Path) {
    std::fs::create_dir_all(root.join("libraries")).unwrap();
    write(&root.join("versions/26.3/26.3.jar"), "");
    write(
        &root.join("versions/26.3/26.3.json"),
        r#"{
          "id": "26.3", "type": "release", "mainClass": "net.minecraft.client.main.Main",
          "javaVersion": {"component": "java-runtime-epsilon", "majorVersion": 25},
          "assetIndex": {"id": "34", "sha1": "x"},
          "libraries": [
            {"name": "org.ow2.asm:asm:9.0", "downloads": {"artifact": {"path": "org/ow2/asm/asm/9.0/asm-9.0.jar"}}},
            {"name": "org.lwjgl:lwjgl:3.4.3"},
            {"name": "org.lwjgl:lwjgl:3.4.3:natives-macos-arm64",
             "rules": [{"action": "allow", "os": {"name": "osx"}}]},
            {"name": "org.lwjgl:lwjgl:3.4.3:natives-windows",
             "rules": [{"action": "allow", "os": {"name": "windows"}}]}
          ],
          "arguments": {
            "default-user-jvm": [{"value": ["-Xmx4G"]}],
            "jvm": [
              {"rules": [{"action": "allow", "os": {"name": "osx"}}], "value": ["-XstartOnFirstThread"]},
              {"rules": [{"action": "allow", "os": {"arch": "x86"}}], "value": "-Xss1M"},
              "-Djava.library.path=${natives_directory}/java", "-cp", "${classpath}"
            ],
            "game": [
              "--username", "${auth_player_name}", "--gameDir", "${game_directory}",
              "--assetsDir", "${assets_root}", "--assetIndex", "${assets_index_name}",
              "--accessToken", "${auth_access_token}", "--clientId", "${clientid}", "--xuid", "${auth_xuid}",
              {"rules": [{"action": "allow", "features": {"is_demo_user": true}}], "value": "--demo"}
            ]
          }
        }"#,
    );
    for loader in ["0.19.5", "0.19.10"] {
        let id = format!("renamed by hand {loader}");
        write(
            &root.join(format!("versions/{id}/{id}.json")),
            &format!(
                r#"{{"id": "{id}", "inheritsFrom": "26.3", "mainClass": "knot.KnotClient",
                  "arguments": {{"game": [], "jvm": ["-DFabricMcEmu= net.minecraft.client.main.Main "]}},
                  "libraries": [{{"name": "org.ow2.asm:asm:9.10.1", "url": "https://maven.example/"}},
                                {{"name": "net.fabricmc:fabric-loader:{loader}"}}]}}"#
            ),
        );
    }
    assets(root);
}

fn prism(root: &Path) -> PathBuf {
    let instance = root.join("instances/cinema");
    write(
        &instance.join("mmc-pack.json"),
        r#"{"formatVersion": 1, "components": [
          {"uid": "org.lwjgl3", "version": "3.4.3", "dependencyOnly": true},
          {"uid": "net.minecraft", "version": "26.3", "important": true},
          {"uid": "org.example.tool", "version": "1", "disabled": true},
          {"uid": "org.example.agent"},
          {"uid": "net.fabricmc.fabric-loader", "version": "0.19.5"}
        ]}"#,
    );
    write(
        &instance.join("instance.cfg"),
        "[General]\nOverrideJavaLocation=true\nJavaPath=java/custom/java\n",
    );
    write(
        &instance.join("patches/org.example.agent.json"),
        r#"{"libraries": [{"name": "org.example:extra:1", "MMC-hint": "local", "MMC-filename": "extra.jar"}]}"#,
    );
    std::fs::create_dir_all(instance.join("minecraft/mods")).unwrap();
    std::fs::create_dir_all(root.join("libraries")).unwrap();
    write(
        &root.join("meta/org.lwjgl3/3.4.3.json"),
        r#"{"libraries": [
          {"name": "org.lwjgl:lwjgl:3.4.3"},
          {"name": "org.lwjgl:lwjgl-natives-macos-arm64:3.4.3",
           "rules": [{"action": "allow", "os": {"name": "osx-arm64"}}]},
          {"name": "org.lwjgl:lwjgl-natives-macos:3.4.3", "rules": [{"action": "allow", "os": {"name": "osx"}}]},
          {"name": "org.lwjgl:lwjgl-natives-windows:3.4.3",
           "rules": [{"action": "allow", "os": {"name": "windows"}}]}
        ]}"#,
    );
    write(
        &root.join("meta/net.minecraft/26.3.json"),
        r#"{"mainClass": "net.minecraft.client.main.Main", "type": "release",
          "assetIndex": {"id": "34"}, "compatibleJavaMajors": [25], "compatibleJavaName": "java-runtime-epsilon",
          "+jvmArgs": ["-XX:StackShadowPages=32"], "+traits": ["FirstThreadOnMacOS"],
          "mainJar": {"name": "com.mojang:minecraft:26.3:client"},
          "minecraftArguments": "--username ${auth_player_name} --version ${version_name} --uuid ${auth_uuid} --accessToken ${auth_access_token} --versionType ${version_type}",
          "libraries": [{"name": "org.ow2.asm:asm:9.0"}]}"#,
    );
    write(
        &root.join("meta/net.fabricmc.fabric-loader/0.19.5.json"),
        r#"{"mainClass": "knot.KnotClient", "libraries": [
          {"name": "org.ow2.asm:asm:9.10.1", "url": "https://maven.example/"},
          {"name": "net.fabricmc:fabric-loader:0.19.5", "url": "https://maven.example"}]}"#,
    );
    assets(root);
    instance
}

fn find(source: &Path, loader: Option<&str>, platform: Platform) -> Result<Installation> {
    Installation::find(source, Wanted { minecraft: "26.3", loader }, platform)
}

fn jars(installation: &Installation) -> Vec<String> {
    let name = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().into_owned();
    installation.classpath.iter().map(name).collect()
}

/// Launches from `dir`, with separate instance and runtime folders.
fn launch(dir: &Path, installation: &Installation, platform: Platform) -> LaunchSpec {
    let java = Java { executable: dir.join("java"), major: 25 };
    let options = LaunchOptions {
        java: &java,
        instance_dir: &dir.join("isolated instance"),
        runtime_dir: &dir.join("runtime"),
        connection_file: &dir.join("runtime/bridge.json"),
        bridge_jar: &dir.join("bridge.jar"),
        memory_mb: 6144,
        hide_window: true,
        extra_jvm_args: &["-XX:+UseZGC".into(), "-XstartOnFirstThread".into()],
    };
    installation.launch_spec(&options, platform).unwrap()
}

fn after<'a>(spec: &'a LaunchSpec, flag: &str) -> &'a str {
    let at = spec.args.iter().position(|a| a == flag).unwrap_or_else(|| panic!("{flag}: {:?}", spec.args));
    &spec.args[at + 1]
}

/// Paths and content of everything below `root`.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for entry in std::fs::read_dir(root).unwrap().flatten() {
        if entry.path().is_dir() {
            out.extend(snapshot(&entry.path()));
        } else {
            out.insert(entry.path(), std::fs::read(entry.path()).unwrap());
        }
    }
    out
}

#[test]
fn vanilla_inheritance_and_rules() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("launcher");
    vanilla(&root);
    let mac = find(&root, Some("0.19.5"), MAC).unwrap();
    assert_eq!(
        jars(&mac),
        [
            "asm-9.10.1.jar",
            "fabric-loader-0.19.5.jar",
            "lwjgl-3.4.3.jar",
            "lwjgl-3.4.3-natives-macos-arm64.jar",
            "26.3.jar"
        ]
    );
    assert_eq!((mac.main_class.as_str(), mac.java_major), ("knot.KnotClient", 25));
    let windows = find(&root, None, WINDOWS).unwrap();
    assert_eq!(windows.loader, "0.19.10", "the newest loader wins when none is asked for");
    assert!(jars(&windows).contains(&"lwjgl-3.4.3-natives-windows.jar".into()));
    assert!(!jars(&windows).iter().any(|j| j.contains("macos")));

    let error = find(&root, Some("0.18.0"), MAC).unwrap_err();
    assert_eq!(error.code, ErrorCode::DependencyMissing);
    assert_eq!(error.available.as_deref(), Some("0.19.5, 0.19.10"));
}

#[test]
fn command_lines_fit_the_platform_and_carry_no_account() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("launcher");
    vanilla(&root);
    let before = snapshot(&root);
    for (platform, separator, first_thread) in [(MAC, ':', 1), (WINDOWS, ';', 0)] {
        let installation = find(&root, Some("0.19.5"), platform).unwrap();
        let spec = launch(dir.path(), &installation, platform);
        let count = |flag: &str| spec.args.iter().filter(|a| *a == flag).count();
        assert_eq!(count("-XstartOnFirstThread"), first_thread);
        assert_eq!(count("-Xss1M") + count("--demo") + count("--clientId") + count("--xuid"), 0);
        assert!(after(&spec, "-cp").contains(&format!("asm-9.10.1.jar{separator}")));
        assert!(!spec.args.iter().any(|a| a.contains("${")));
        assert!(spec.args.contains(&"-Xmx6144m".into()) && !spec.args.contains(&"-Xmx4G".into()));
        assert_eq!(count("-Dframeport.window=hidden"), usize::from(platform == WINDOWS));
        assert_eq!(after(&spec, "--accessToken"), "0");
        assert_eq!(after(&spec, "--username"), "Frameport");
        assert_eq!(after(&spec, "--gameDir"), dir.path().join("isolated instance").to_str().unwrap());
        assert!(spec.args.iter().any(|a| a.starts_with("-Dframeport.bridge=") && a.ends_with("bridge.json")));
        assert!(spec.args.iter().any(|a| a.starts_with("-Dfabric.addMods=") && a.ends_with("bridge.jar")));
        let assets = Path::new(after(&spec, "--assetsDir")).to_owned();
        assert!(assets.starts_with(dir.path().join("runtime")), "skins are cached here");
        assert_eq!(std::fs::read(assets.join("objects/ab/abcd")).unwrap(), b"x");
        assert!(assets.join("indexes/34.json").is_file());
    }
    assert_eq!(snapshot(&root), before, "the source installation is read-only");
}

#[test]
fn prism_components() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("prism");
    let instance = prism(&root);
    let mac = find(&instance, Some("0.19.5"), MAC).unwrap();
    assert_eq!(
        jars(&mac),
        [
            "lwjgl-3.4.3.jar",
            "lwjgl-natives-macos-arm64-3.4.3.jar",
            "asm-9.10.1.jar",
            "extra.jar",
            "fabric-loader-0.19.5.jar",
            "minecraft-26.3-client.jar"
        ]
    );
    assert!(mac.classpath[3].starts_with(&instance), "local libraries live in the instance");
    assert_eq!(mac.java_candidates[0], root.join("java/custom/java"));
    assert_eq!(mac.mods_dir, instance.join("minecraft/mods"));
    let spec = launch(dir.path(), &mac, MAC);
    let main = spec.args.iter().position(|a| a == "knot.KnotClient").unwrap();
    assert!(spec.args[..main].contains(&"-XX:StackShadowPages=32".into()));
    assert_eq!(spec.args[main + 1..][..4], ["--username", "Frameport", "--version", "26.3"]);
    assert_eq!(after(&spec, "--uuid"), PLAYER_UUID);

    let windows = find(&instance, None, WINDOWS).unwrap();
    assert!(jars(&windows).contains(&"lwjgl-natives-windows-3.4.3.jar".into()));
    let spec = launch(dir.path(), &windows, WINDOWS);
    assert!(!spec.args.contains(&"-XstartOnFirstThread".into()));

    let wrong = Installation::find(&instance, Wanted { minecraft: "26.2", loader: None }, MAC).unwrap_err();
    assert_eq!((wrong.code, wrong.available.as_deref()), (ErrorCode::ProfileMismatch, Some("26.3")));
}

#[test]
fn unknown_folders_and_hostile_versions_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(find(dir.path(), None, MAC).unwrap_err().code, ErrorCode::DependencyMissing);
    assert_eq!(find(&dir.path().join("absent"), None, MAC).unwrap_err().code, ErrorCode::DependencyMissing);
    let wanted = Wanted { minecraft: "../../elsewhere", loader: None };
    assert_eq!(Installation::find(dir.path(), wanted, MAC).unwrap_err().code, ErrorCode::UnsafePath);
}
