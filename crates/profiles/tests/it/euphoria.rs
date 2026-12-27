//! A made-up pack and a made-up patch in the format of the real ones.

use crate::{activate::Bench, *};
use bzip2::{Compression, write::BzEncoder};
use frameport_profiles::{Facts, euphoria::MOD_ID, shader, validate};
use sha2::{Digest as _, Sha256};

const COMMON: &str = "shaders/lib/common.glsl";
const ORIGINAL: &[(&str, &[u8])] = &[
    (COMMON, b"#define SHADER_STYLE 4 //[1 4]\n#define BLOOM 1 //[0 1 2]\n"),
    ("shaders/shaders.properties", b"screen = <profile> BLOOM\nprofile.LOW = BLOOM=0\n"),
    ("shaders/final.fsh", b"#include \"/lib/common.glsl\"\n"),
];
const PATCHED: &[(&str, &[u8])] = &[
    (COMMON, b"#define SHADER_STYLE 1 //[1 4]\n#define BLOOM 1 //[0 1 2]\n#define AURORA 0 //[0 1 2]\n"),
    ("shaders/lib/misc/myFile.glsl", b"\n"),
    (
        "shaders/shaders.properties",
        b"screen = <profile> <profile2> BLOOM AURORA\nprofile.LOW = BLOOM=0\nprofile.EXTREME = BLOOM=2 AURORA=2\n",
    ),
    ("shaders/final.fsh", b"#include \"/lib/common.glsl\"\n"),
];
const PATCHED_NAME: &str = "ComplementaryReimagined_r9.1 + EuphoriaPatches_1.2.3";

/// Written apart from the code under test, so both have to agree.
fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut entries: Vec<(String, Option<&[u8]>)> =
        files.iter().map(|(name, data)| (name.to_string(), Some(*data))).collect();
    let folders = ["", "shaders", "shaders/lib", "shaders/lib/misc"];
    let used = |f: &&str| files.iter().any(|(name, _)| f.is_empty() || name.starts_with(&format!("{f}/")));
    entries.extend(folders.iter().filter(|f| used(f)).map(|f| (f.to_string(), None)));
    entries.sort();
    let mut out = Vec::new();
    for (name, data) in entries {
        let (name, kind) = if data.is_some() { (name, '0') } else { (format!("{name}/"), '5') };
        let data = data.unwrap_or_default();
        let zeros = |n: usize| "\0".repeat(n);
        let before = format!(
            "{name}{}0100644 0000000 0000000 {:011o} 00000000000 ",
            zeros(100 - name.len()),
            data.len()
        );
        let after = format!("{kind}{}ustar\x0000{}0000000 0000000 {}", zeros(100), zeros(64), zeros(167));
        let sum: u32 = before.bytes().chain(after.bytes()).map(u32::from).sum::<u32>() + 8 * 32;
        let start = out.len();
        out.extend(format!("{before}{sum:06o}\0 {after}").bytes());
        assert_eq!(out.len() - start, 512);
        out.extend(data);
        out.resize(out.len().next_multiple_of(512), 0);
    }
    out.extend([0; 1024]);
    out
}

fn bzip(data: &[u8]) -> Vec<u8> {
    let mut out = BzEncoder::new(Vec::new(), Compression::best());
    out.write_all(data).unwrap();
    out.finish().unwrap()
}

/// Reuses the first block, repeats it from an earlier place and adds the rest.
fn bsdiff(old: &[u8], new: &[u8]) -> Vec<u8> {
    let number = |n: i64| (n.unsigned_abs() | if n < 0 { 1 << 63 } else { 0 }).to_le_bytes();
    let difference: Vec<u8> = new[..200].iter().zip(old).map(|(n, o)| n.wrapping_sub(*o)).collect();
    let steps = [[100, 0, 0], [0, 0, 7], [0, 0, -7], [100, new.len() as i64 - 200, -50]];
    let control = bzip(&steps.concat().into_iter().flat_map(number).collect::<Vec<_>>());
    let (difference, extra) = (bzip(&difference), bzip(&new[200..]));
    let lengths = [control.len(), difference.len(), new.len()].map(|n| number(n as i64));
    [b"BSDIFF40".as_slice(), &lengths.concat(), &control, &difference, &extra].concat()
}

fn patch_file() -> Vec<u8> {
    let original: Vec<_> = ORIGINAL
        .iter()
        .map(|(name, data)| (*name, String::from_utf8_lossy(data).replace("STYLE 4", "STYLE 1")))
        .collect();
    let original: Vec<_> = original.iter().map(|(n, d)| (*n, d.as_bytes())).collect();
    let (old, new) = (tar(&original), tar(PATCHED));
    let sha = |data: &[u8]| Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect::<String>();
    let header = format!(
        "tarFormat=1\npatchName=EuphoriaPatches\npatchVersion=_1.2.3\nbaseName=Complementary\n\
         baseVersion=_r9.1\nbaseTarSize={}\nbaseTarSha256={}\npatchedTarSize={}\npatchedTarSha256={}\n",
        old.len(),
        sha(&old),
        new.len(),
        sha(&new)
    );
    let payload = bsdiff(&old, &new);
    [
        b"SPTCHEAGLE\0\x01".as_slice(),
        &(header.len() as u32).to_be_bytes(),
        header.as_bytes(),
        &[0; 4],
        &(payload.len() as u64).to_be_bytes(),
        &payload,
        &[0; 32],
    ]
    .concat()
}

/// A profile with Iris, the mod and a pack.
fn spec(world: &World, pack: &str, files: &[(&str, &[u8])], patch: &[u8]) -> ProfileSpec {
    let json = format!(r#"{{"schemaVersion":1,"id":"{MOD_ID}","version":"1.2.3-r9.1-fabric"}}"#);
    let jar = zip(&[("fabric.mod.json", json.as_bytes()), ("EuphoriaPatches_1.2.3.patch", patch)]);
    let ImportResult::Mod { entry, .. } =
        world.import(&world.write("euphoria.jar", &jar), ImportKind::Mod).unwrap()
    else {
        panic!("not a mod");
    };
    let mut spec = world.spec();
    spec.mods.push(entry);
    spec.shader = Some(ShaderSelection {
        enabled: true,
        content: world.pack(&world.write(pack, &zip(files)), ImportKind::Shader),
        preset: Some("EXTREME".into()),
        options: [("AURORA".into(), "1".into())].into(),
    });
    spec
}

fn errors(world: &World, spec: &ProfileSpec) -> Vec<String> {
    let facts = Facts::load(spec, &world.store, &Limits::default()).unwrap();
    validate(spec, &facts).errors.into_iter().map(|e| e.message).collect()
}

#[test]
fn options_of_the_patched_pack_can_be_used() {
    let bench = Bench::new();
    // The mod renames a pack that the user has renamed.
    let spec = spec(&bench.world, "My Reimagined.zip", ORIGINAL, &patch_file());
    assert_eq!(errors(&bench.world, &spec), [] as [&str; 0]);

    let instance = bench.run(&revision(spec.clone())).unwrap();
    let read = |path: &str| fs::read_to_string(instance.dir.join(path)).unwrap();
    assert!(read("config/iris.properties").contains(&format!("shaderPack={PATCHED_NAME}\n")));
    assert_eq!(
        read(&format!("shaderpacks/{PATCHED_NAME}.txt")),
        "AAA_THIS_IS_A_EUPHORIA_PATCHES_SETTINGS_FILE=true\nAAB_FOR_EUPHORIA_PATCHES_VERSION_1_2_3=true\n\
         AURORA=1\nBLOOM=2\n"
    );
    assert!(read("config/euphoria_patcher/settings.toml").contains("doPopUpLogging = false"));
    // Only the original is there. The mod does the rest.
    let packs = fs::read_dir(instance.dir.join("shaderpacks")).unwrap();
    let mut packs: Vec<_> = packs.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    packs.sort();
    assert_eq!(packs, [format!("{PATCHED_NAME}.txt"), "ComplementaryReimagined_r9.1.zip".into()]);
}

#[test]
fn files_of_the_profile_are_kept() {
    let bench = Bench::new();
    let mut spec = spec(&bench.world, "ComplementaryReimagined_r9.1.zip", ORIGINAL, &patch_file());
    let shader = spec.shader.as_mut().unwrap();
    (shader.preset, shader.options) = Default::default();
    let settings = format!("shaderpacks/{PATCHED_NAME}.txt");
    spec.config_files = [
        ("config/iris.properties".to_owned(), "#EuphoriaPatches\n".to_owned()),
        ("config/euphoria_patcher/settings.toml".to_owned(), "[updates]\n".to_owned()),
        (settings.clone(), "AURORA=2\n".to_owned()),
    ]
    .into();
    let instance = bench.run(&revision(spec)).unwrap();
    let read = |path: &str| fs::read_to_string(instance.dir.join(path)).unwrap();
    assert!(read("config/iris.properties").contains(&format!("shaderPack={PATCHED_NAME}\n")));
    assert_eq!(read("config/euphoria_patcher/settings.toml"), "[updates]\n");
    assert_eq!(read(&settings), "AURORA=2\n");
}

#[test]
fn a_report_lists_what_the_mod_adds() {
    let world = World::new();
    let mut spec = spec(&world, "ComplementaryReimagined_r9.1.zip", ORIGINAL, &patch_file());
    let settings = "AAA_THIS_IS_A_EUPHORIA_PATCHES_SETTINGS_FILE=true\nAURORA=2\nBLOOM=7\n";
    let report = shader::report(&spec, &world.store, Some(settings)).unwrap();
    assert_eq!((report.pack.as_str(), report.presets.len()), (PATCHED_NAME, 2));
    assert_eq!(report.patched_by.as_deref(), Some("Euphoria Patches 1.2.3"));
    assert!(report.options.iter().any(|o| o.name == "AURORA"), "{report:?}");
    assert_eq!(report.warnings, [] as [&str; 0]);
    let found = report.settings.unwrap();
    assert_eq!(found.values, [("AURORA".to_owned(), "2".to_owned())].into());
    assert_eq!(found.unknown.len(), 1);

    spec.mods.last_mut().unwrap().enabled = false;
    let report = shader::report(&spec, &world.store, None).unwrap();
    assert_eq!((report.presets, report.patched_by), (vec!["LOW".to_owned()], None));
    assert_eq!(errors(&world, &spec).len(), 2);
}

#[test]
fn packs_that_do_not_fit_are_explained() {
    let bench = Bench::new();
    let changed = [ORIGINAL, &[("shaders/new.glsl", b"x".as_slice())]].concat();
    let other = spec(&bench.world, "ComplementaryReimagined_r9.2.zip", &changed, &patch_file());
    let [message] = &errors(&bench.world, &other)[..] else { panic!("one error") };
    assert!(message.contains("needs the original Complementary r9.1"), "{message}");
    assert_eq!(bench.run(&revision(other)).unwrap_err().code, ErrorCode::ProfileMismatch);

    let unreadable = spec(&bench.world, "ComplementaryReimagined_r9.1.zip", ORIGINAL, b"new format");
    let [message] = &errors(&bench.world, &unreadable)[..] else { panic!("one error") };
    assert!(message.contains("cannot read the patch"), "{message}");

    // Already patched, or made by someone else: the game uses it as it is.
    for (name, files, warnings) in [("Patched.zip", PATCHED, 0), ("Demo.zip", SHADER, 1)] {
        let mut spec = spec(&bench.world, name, files, &patch_file());
        let shader = spec.shader.as_mut().unwrap();
        (shader.preset, shader.options) = Default::default();
        let facts = Facts::load(&spec, &bench.world.store, &Limits::default()).unwrap();
        assert!(validate(&spec, &facts).valid);
        let about = |w: &&String| w.contains("Euphoria");
        assert_eq!(facts.shader.unwrap().warnings.iter().filter(about).count(), warnings, "{name}");
        let instance = bench.run(&revision(spec)).unwrap();
        let iris = fs::read_to_string(instance.dir.join("config/iris.properties")).unwrap();
        assert!(iris.contains(&format!("shaderPack={name}\n")), "{iris}");
    }
}
