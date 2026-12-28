//! Le programme entier, sur le rendu logiciel de Microsoft. Il est présent sur toute machine
//! Windows : ces tests tournent donc sans carte graphique.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Une partie du nom de la carte logicielle, « Microsoft Basic Render Driver ».
const SOFTWARE: &str = "Basic Render";

struct Output {
    code: i32,
    text: String,
}

impl Output {
    /// La ligne du tableau qui parle de ce pipeline.
    fn row(&self, pipeline: &str) -> &str {
        self.text
            .lines()
            .find(|line| line.split_whitespace().next() == Some(pipeline))
            .unwrap_or_else(|| panic!("pas de ligne « {pipeline} » dans :\n{}", self.text))
    }
}

fn psobench(args: &[&str], simulate: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_psobench"));
    command.args(args).env_remove("PSOBENCH_SIMULATE");
    // Le programme cherche dxc autour de lui. Compilé hors du dépôt (CARGO_TARGET_DIR), il n'y
    // trouverait pas `tools\dxc` : le dépôt lui est alors désigné.
    if std::env::var_os("PSOBENCH_DXC").is_none() {
        command.env("PSOBENCH_DXC", env!("CARGO_MANIFEST_DIR"));
    }
    if let Some(simulate) = simulate {
        command.env("PSOBENCH_SIMULATE", simulate);
    }
    let output = command.output().expect("lancement de psobench");
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    Output { code: output.status.code().unwrap_or(-1), text }
}

/// Un dossier vide et propre à ce test, dans le dossier de travail de cargo.
fn folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// Un rendu logiciel ancien ne connaît pas les mesh shaders. Le banc le dit alors et passe au
/// pipeline suivant : sur une telle machine, c'est ce que ces tests vérifient.
fn created_or_unsupported(row: &str) -> bool {
    row.contains("réussi") || (row.contains("non tenté") && row.contains("ne prend pas en charge les mesh shaders"))
}

const SIMPLE: &str = "RWStructuredBuffer<uint> Sortie : register(u0);\n[numthreads(1, 1, 1)]\nvoid main(uint3 id : SV_DispatchThreadID)\n{\n    Sortie[id.x] = id.x;\n}\n";

#[test]
fn the_examples_are_tried_one_by_one_and_reported() {
    let out = folder("exemples");
    let run = psobench(&["run", "shaders", "--adapter", SOFTWARE, "--out", text(&out)], None);
    assert_eq!(run.code, 0, "{}", run.text);
    assert!(run.row("triangle").contains("réussi"), "{}", run.text);
    assert!(run.row("vagues").contains("réussi"), "{}", run.text);
    let mesh = run.row("maillage");
    assert!(mesh.contains("maillage   ") && created_or_unsupported(mesh), "{}", run.text);

    let report: serde_json::Value = serde_json::from_slice(&fs::read(out.join("rapport.json")).unwrap()).unwrap();
    let results = report["results"].as_array().unwrap();
    assert_eq!(results.len(), 7);
    assert!(results.iter().any(|r| r["name"] == "triangle" && r["signature"] == "ok"));
    assert!(report["entry_salt"].is_string(), "le cache est contourné par défaut");
    assert!(out.join("triangle").join("job.json").is_file(), "de quoi rejouer chaque pipeline");
}

#[test]
fn list_marks_the_card_taken_by_default() {
    let run = psobench(&["list"], None);
    assert_eq!(run.code, 0, "{}", run.text);
    let lines: Vec<&str> = run.text.lines().collect();
    assert!(lines.iter().any(|line| line.contains(SOFTWARE) && line.contains("(logicielle)")), "{}", run.text);

    // Une seule carte est prise par défaut, et jamais la carte logicielle. Sur une machine sans
    // carte matérielle, aucune ne l'est.
    let hardware = lines.iter().filter(|line| !line.contains("(logicielle)")).count();
    let marked: Vec<&&str> = lines.iter().filter(|line| line.contains("(par défaut)")).collect();
    assert_eq!(marked.len(), hardware.min(1), "{}", run.text);
    assert!(marked.iter().all(|line| !line.contains("(logicielle)")), "{}", run.text);
}

#[test]
fn a_crash_is_reported_with_its_module_and_fails_the_run() {
    let shaders = folder("plantage-shaders");
    fs::write(shaders.join("simple.cs.hlsl"), SIMPLE).unwrap();
    let out = folder("plantage");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out)], Some("crash"));
    assert_eq!(run.code, 1, "{}", run.text);
    let row = run.row("simple");
    assert!(row.contains("PLANTÉ") && row.contains("0xC0000005") && row.contains("psobench.exe+0x"), "{row}");
    assert!(run.text.contains("Rejouer simple"), "{}", run.text);

    // Le rapport garde la pile d'appels, de l'endroit de la faute jusqu'au lancement du fil.
    let report: serde_json::Value = serde_json::from_slice(&fs::read(out.join("rapport.json")).unwrap()).unwrap();
    let result = &report["results"][0];
    assert_eq!(result["signature"], "crashed:C0000005:psobench.exe");
    let stack: Vec<&str> = result["stack"].as_array().expect("une pile").iter().filter_map(|frame| frame.as_str()).collect();
    assert!(stack.len() >= 3 && stack[0].starts_with("psobench.exe+0x"), "{stack:?}");
    assert!(stack.iter().any(|frame| frame.to_ascii_lowercase().starts_with("ntdll.dll+0x")), "{stack:?}");
}

#[test]
fn an_exception_raised_through_windows_is_blamed_on_its_caller() {
    // `throw` en C++ : Windows lève l'exception depuis KERNELBASE.dll, pour le compte de celui
    // qui la lance. C'est lui que le résultat doit nommer.
    let shaders = folder("exception-shaders");
    fs::write(shaders.join("simple.cs.hlsl"), SIMPLE).unwrap();
    let out = folder("exception");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out)], Some("throw"));
    assert_eq!(run.code, 1, "{}", run.text);
    let row = run.row("simple");
    assert!(row.contains("PLANTÉ") && row.contains("0xE06D7363 (exception C++ non rattrapée)"), "{row}");
    assert!(row.contains("dans psobench.exe+0x") && row.contains(", via KERNELBASE.dll+0x"), "{row}");

    let report: serde_json::Value = serde_json::from_slice(&fs::read(out.join("rapport.json")).unwrap()).unwrap();
    let result = &report["results"][0];
    assert_eq!(result["signature"], "crashed:E06D7363:psobench.exe");
    let stack: Vec<&str> = result["stack"].as_array().expect("une pile").iter().filter_map(|frame| frame.as_str()).collect();
    assert!(stack[0].starts_with("KERNELBASE.dll+0x") && stack[1].starts_with("psobench.exe+0x"), "{stack:?}");
}

#[test]
fn a_call_into_nowhere_is_blamed_on_its_caller() {
    // Un pointeur de fonction qui ne mène nulle part : l'exception n'a lieu dans aucun module,
    // et seule la pile dit qui a fait l'appel.
    let shaders = folder("saut-shaders");
    fs::write(shaders.join("simple.cs.hlsl"), SIMPLE).unwrap();
    let out = folder("saut");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out)], Some("jump"));
    assert_eq!(run.code, 1, "{}", run.text);
    let row = run.row("simple");
    assert!(row.contains("PLANTÉ") && row.contains("0xC0000005") && row.contains("dans psobench.exe+0x") && row.contains(", via ?+0x10"), "{row}");
    let report: serde_json::Value = serde_json::from_slice(&fs::read(out.join("rapport.json")).unwrap()).unwrap();
    assert_eq!(report["results"][0]["signature"], "crashed:C0000005:psobench.exe");
}

#[test]
fn a_stack_overflow_is_still_reported_with_its_module() {
    // Un compilateur qui s'appelle lui-même sans fin : il ne reste presque plus de pile pour le dire.
    let shaders = folder("debordement-shaders");
    fs::write(shaders.join("simple.cs.hlsl"), SIMPLE).unwrap();
    let out = folder("debordement");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out)], Some("overflow"));
    assert_eq!(run.code, 1, "{}", run.text);
    let row = run.row("simple");
    assert!(row.contains("PLANTÉ") && row.contains("0xC00000FD (dépassement de pile) dans psobench.exe+0x"), "{row}");
}

#[test]
fn an_error_of_psobench_itself_is_not_a_driver_fault() {
    let shaders = folder("erreur-shaders");
    fs::write(shaders.join("simple.cs.hlsl"), SIMPLE).unwrap();
    let out = folder("erreur");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out)], Some("panic"));
    assert_eq!(run.code, 0, "{}", run.text);
    let row = run.row("simple");
    assert!(row.contains("non tenté") && row.contains("erreur interne de psobench") && row.contains("erreur simulée"), "{row}");
    assert!(!run.text.contains("Rejouer"), "{}", run.text);
}

#[test]
fn a_job_is_replayed_after_a_restart_and_from_another_folder() {
    let shaders = folder("rejeu-shaders");
    fs::write(shaders.join("simple.cs.hlsl"), SIMPLE).unwrap();
    let out = folder("rejeu");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out)], None);
    assert_eq!(run.code, 0, "{}", run.text);

    // Le travail désigne ses fichiers par leur nom, et sa carte par son modèle aussi.
    let read = |path: &Path| -> serde_json::Value { serde_json::from_slice(&fs::read(path).unwrap()).unwrap() };
    let mut job = read(&out.join("simple").join("job.json"));
    assert_eq!((&job["root_signature"], &job["cs"]), (&serde_json::json!("racine.bin"), &serde_json::json!("cs.dxil")));
    assert!(job["adapter"].as_str().is_some_and(|name| name.contains(SOFTWARE)) && job["vendor"].as_u64().is_some_and(|id| id != 0), "{job}");

    // Le lendemain : Windows a donné un autre identifiant à la carte, et le dossier a changé de place.
    let moved = folder("rejeu-ailleurs").join("simple");
    fs::rename(out.join("simple"), &moved).unwrap();
    let job_path = moved.join("job.json");
    (job["luid_high"], job["luid_low"]) = (0x1234.into(), 0x7FFF_0001u32.into());
    fs::write(&job_path, job.to_string()).unwrap();
    let replay = |path: &Path| -> serde_json::Value {
        let child = psobench(&["--child", text(path)], None);
        assert_eq!(child.code, 0, "{}", child.text);
        serde_json::from_str(child.text.lines().last().unwrap_or_default()).unwrap_or_else(|_| panic!("{}", child.text))
    };
    assert_eq!(replay(&job_path)["status"], "ok");

    // Une carte qui n'est pas sur cette machine : le rejeu le dit, et ne prend pas la première venue.
    (job["adapter"], job["vendor"], job["device"]) = ("Carte d'ailleurs".into(), 0x1234.into(), 0x5678.into());
    fs::write(&job_path, job.to_string()).unwrap();
    let answer = replay(&job_path);
    assert_eq!(answer["status"], "setup");
    assert!(answer["message"].as_str().is_some_and(|m| m.contains("carte introuvable : Carte d'ailleurs [1234:5678]")), "{answer}");
}

#[test]
fn a_hang_is_stopped_at_the_timeout() {
    let shaders = folder("blocage-shaders");
    fs::write(shaders.join("simple.cs.hlsl"), SIMPLE).unwrap();
    let out = folder("blocage");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out), "--timeout", "2"], Some("hang"));
    assert_eq!(run.code, 1, "{}", run.text);
    assert!(run.row("simple").contains("BLOQUÉ"), "{}", run.text);
}

#[test]
fn only_the_marked_pipeline_is_faulty() {
    let shaders = folder("cible-shaders");
    fs::write(shaders.join("sain.cs.hlsl"), SIMPLE).unwrap();
    fs::write(shaders.join("fautif.cs.hlsl"), SIMPLE.replace("id.x;", "id.x + 12345;")).unwrap();
    let out = folder("cible");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out)], Some("crash-if:12345"));
    assert_eq!(run.code, 1, "{}", run.text);
    assert!(run.row("fautif").contains("PLANTÉ"), "{}", run.text);
    assert!(run.row("sain").contains("réussi"), "{}", run.text);
}

#[test]
fn a_lost_device_is_reported_with_the_reason_direct3d_gives() {
    let shaders = folder("perdue-shaders");
    fs::write(shaders.join("sain.cs.hlsl"), SIMPLE).unwrap();
    fs::write(shaders.join("fautif.cs.hlsl"), SIMPLE.replace("id.x;", "id.x + 12345;")).unwrap();
    let out = folder("perdue");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out)], Some("lost-if:12345"));

    // Une carte perdue est un défaut du pilote : le lancement échoue, et le pipeline se rejoue.
    assert_eq!(run.code, 1, "{}", run.text);
    assert!(run.row("fautif").contains("CARTE PERDUE") && run.row("fautif").contains("0x887A"), "{}", run.text);
    assert!(run.row("sain").contains("réussi"), "{}", run.text);
    assert!(run.text.contains("Bilan : 1 réussi(s), 1 carte perdue") && run.text.contains("Rejouer fautif"), "{}", run.text);

    // Le rapport garde ce que GetDeviceRemovedReason a rendu, code et nom, et rien pour un pipeline créé.
    let report: serde_json::Value = serde_json::from_slice(&fs::read(out.join("rapport.json")).unwrap()).unwrap();
    let result = |name: &str| report["results"].as_array().unwrap().iter().find(|r| r["name"] == name).unwrap().clone();
    let lost = result("fautif");
    assert_eq!(lost["status"], "lost");
    assert!(lost["signature"].as_str().is_some_and(|s| s.starts_with("lost:887A")), "{lost}");
    let reason = &lost["removed_reason"];
    let known = ["0x887A0005", "0x887A0006", "0x887A0007", "0x887A0020"];
    assert!(reason["code"].as_str().is_some_and(|code| known.contains(&code)), "{lost}");
    assert!(reason["name"].as_str().is_some_and(|name| name.starts_with("DXGI_ERROR_")), "{lost}");
    assert!(result("sain")["removed_reason"].is_null());
}

/// Le dossier du vrai compilateur : celui qu'on a désigné au banc, sinon celui du dépôt.
fn compiler_folder() -> PathBuf {
    let root = std::env::var_os("PSOBENCH_DXC").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let places = [root.clone(), root.join("tools").join("dxc").join("bin").join("x64")];
    places.into_iter().find(|dir| dir.join("dxcompiler.dll").is_file()).expect("dxcompiler.dll, pour les tests")
}

#[test]
fn a_compiler_found_in_the_current_folder_is_not_loaded() {
    // Le programme installé quelque part, le compilateur de Microsoft à côté de lui.
    let installed = folder("dll-programme");
    let program = installed.join("psobench.exe");
    fs::copy(env!("CARGO_BIN_EXE_psobench"), &program).unwrap();
    for dll in ["dxcompiler.dll", "dxil.dll"] {
        if compiler_folder().join(dll).is_file() {
            fs::copy(compiler_folder().join(dll), installed.join(dll)).unwrap();
        }
    }
    // Un dépôt de shaders venu d'ailleurs, avec un fichier qui porte le nom du compilateur.
    let shaders = folder("dll-du-depot");
    fs::write(shaders.join("simple.cs.hlsl"), SIMPLE).unwrap();
    fs::write(shaders.join("dxcompiler.dll"), "ceci n'est pas le compilateur de Microsoft").unwrap();
    let out = folder("dll-du-depot-sortie");

    // Lancé depuis ce dépôt, sans rien lui désigner.
    let mut command = Command::new(&program);
    command.current_dir(&shaders).args(["run", ".", "--adapter", SOFTWARE, "--out", text(&out)]);
    command.env_remove("PSOBENCH_SIMULATE").env_remove("PSOBENCH_DXC");
    let output = command.output().expect("lancement de psobench");
    let shown = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));

    // C'est le compilateur posé à côté du programme qui a servi : le pipeline est créé.
    assert_eq!(output.status.code(), Some(0), "{shown}");
    assert!(shown.contains("Bilan : 1 réussi(s)"), "{shown}");
    let line = shown.lines().find(|line| line.starts_with("dxc ")).unwrap_or_default();
    assert!(line.contains("dll-programme") && !line.contains("dll-du-depot"), "{shown}");
    // Et celui du dossier courant est signalé, pour qui comptait dessus.
    assert!(shown.contains("Note    : le dxcompiler.dll du dossier courant n'a pas été chargé"), "{shown}");
}

#[test]
fn a_shader_that_does_not_compile_is_skipped_and_the_rest_still_runs() {
    let shaders = folder("faute-shaders");
    fs::write(shaders.join("bon.cs.hlsl"), SIMPLE).unwrap();
    fs::write(shaders.join("faux.cs.hlsl"), SIMPLE.replace("id.x;", "inconnue;")).unwrap();
    let out = folder("faute");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out)], None);
    assert_eq!(run.code, 0, "une erreur HLSL n'est pas une faute du pilote : {}", run.text);
    assert!(run.row("bon").contains("réussi"), "{}", run.text);
    let row = run.row("faux");
    assert!(row.contains("ignoré") && row.contains("faux.cs.hlsl:5") && row.contains("inconnue"), "{row}");
}

#[test]
fn a_pair_that_does_not_link_is_refused_with_the_reason() {
    let shaders = folder("paire-shaders");
    fs::write(shaders.join("paire.vs.hlsl"), "float4 main(float3 p : POSITION) : SV_Position\n{\n    return float4(p, 1);\n}\n").unwrap();
    fs::write(
        shaders.join("paire.ps.hlsl"),
        "float4 main(float4 p : SV_Position, float2 uv : TEXCOORD0) : SV_Target0\n{\n    return float4(uv, 0, 1);\n}\n",
    )
    .unwrap();
    let out = folder("paire");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out)], None);
    assert_eq!(run.code, 0, "{}", run.text);
    let row = run.row("paire");
    assert!(row.contains("refusé") && row.contains("ne couvrent pas"), "{row}");
}

#[test]
fn stages_that_use_the_same_registers_differently_still_make_a_pipeline() {
    // Quatre textures en t0 pour le vertex shader, une autre en t2 pour le pixel shader : vues de
    // tout le pipeline, ces plages se recouvrent. Chaque étape reçoit donc ses propres tables.
    const SAMPLER: &str = "SamplerState Lisse : register(s0);\n";
    let shaders = folder("registres-shaders");
    let write = |name: &str, text: String| fs::write(shaders.join(name), text).unwrap();
    write(
        "relief.vs.hlsl",
        format!(
            "Texture2D<float4> Hauteurs[4] : register(t0);\n{SAMPLER}\
             float4 main(float3 p : POSITION, uint couche : COUCHE) : SV_Position\n{{\n    return float4(p, 1) + Hauteurs[couche & 3].SampleLevel(Lisse, p.xy, 0);\n}}\n"
        ),
    );
    write(
        "relief.ps.hlsl",
        format!("Texture2D<float4> Couleur : register(t2);\n{SAMPLER}float4 main(float4 p : SV_Position) : SV_Target0\n{{\n    return Couleur.Sample(Lisse, p.xy);\n}}\n"),
    );
    // La même chose entre un mesh shader et son pixel shader.
    const FACE: &str = "cbuffer Vue : register(b0) { float4 Decalage[2]; };\n[outputtopology(\"triangle\")]\n[numthreads(3, 1, 1)]\n\
        void main(uint fil : SV_GroupThreadID, out vertices float4 sommets[3] : SV_Position, out indices uint3 triangles[1])\n{\n\
        \x20   SetMeshOutputCounts(3, 1);\n    sommets[fil] = float4(fil, 0, 0, 1) + Decalage[fil & 1];\n    triangles[0] = uint3(0, 1, 2);\n}\n";
    write(
        "dalle.mesh.hlsl",
        format!(
            "Texture2D<float4> Hauteurs[4] : register(t0);\n{SAMPLER}{}",
            FACE.replace("+ Decalage[fil & 1]", "+ Decalage[fil & 1] + Hauteurs[fil].SampleLevel(Lisse, 0, 0)")
        ),
    );
    write(
        "dalle.ps.hlsl",
        format!("Texture2D<float4> Couleur : register(t2);\n{SAMPLER}float4 main(float4 p : SV_Position) : SV_Target0\n{{\n    return Couleur.Sample(Lisse, p.xy);\n}}\n"),
    );

    let out = folder("registres");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out)], None);
    assert_eq!(run.code, 0, "{}", run.text);
    assert!(run.row("relief").contains("réussi"), "{}", run.text);
    assert!(created_or_unsupported(run.row("dalle")), "{}", run.text);
    assert!(!run.text.contains("ignoré"), "{}", run.text);
}

#[test]
fn reduction_keeps_only_what_the_fault_needs() {
    let out = folder("reduction");
    let original = fs::read_to_string("shaders/vagues.cs.hlsl").unwrap();
    let run = psobench(&["reduce", "shaders/vagues.cs.hlsl", "--adapter", SOFTWARE, "--out", text(&out)], Some("crash-if:WavePrefixSum"));
    assert_eq!(run.code, 0, "{}", run.text);

    let reduced = fs::read_to_string(out.join("reduit").join("vagues.cs.hlsl")).unwrap();
    assert!(reduced.contains("WavePrefixSum"), "{reduced}");
    assert!(!reduced.contains("WaveActiveBallot") && !reduced.contains("//"), "{reduced}");
    assert!(reduced.lines().count() * 2 < original.lines().count(), "{reduced}");

    // Le dossier écrit se relit tel quel, et le défaut y est toujours.
    let again =
        psobench(&["run", text(&out.join("reduit")), "--adapter", SOFTWARE, "--out", text(&out.join("verif"))], Some("crash-if:WavePrefixSum"));
    assert!(again.row("vagues").contains("PLANTÉ"), "{}", again.text);
    // Et sans la simulation, le shader réduit est un shader valide.
    let healthy = psobench(&["run", text(&out.join("reduit")), "--adapter", SOFTWARE, "--out", text(&out.join("sain"))], None);
    assert!(healthy.row("vagues").contains("réussi"), "{}", healthy.text);
}

#[test]
fn a_reduced_shader_takes_its_headers_along() {
    let shaders = folder("reduction-entetes-shaders");
    fs::create_dir_all(shaders.join("commun")).unwrap();
    fs::write(shaders.join("commun").join("outils.hlsli"), "#include \"reglages.hlsli\"\nfloat Gain(float x) { return x * GAIN; }\n").unwrap();
    fs::write(shaders.join("commun").join("reglages.hlsli"), "#define GAIN 2.0\n").unwrap();
    let source = "#include \"commun/outils.hlsli\"\nRWTexture2D<float4> Sortie : register(u0);\n// Un commentaire qui partira.\n\
                  [numthreads(8, 8, 1)]\nvoid main(uint3 id : SV_DispatchThreadID)\n{\n    float inutile = id.x;\n    Sortie[id.xy] = Gain(id.y);\n}\n";
    fs::write(shaders.join("flou.cs.hlsl"), source).unwrap();

    let out = folder("reduction-entetes");
    let run = psobench(&["reduce", text(&shaders.join("flou.cs.hlsl")), "--adapter", SOFTWARE, "--out", text(&out)], Some("crash-if:Gain(id.y)"));
    assert_eq!(run.code, 0, "{}", run.text);

    let reduit = out.join("reduit");
    let reduced = fs::read_to_string(reduit.join("flou.cs.hlsl")).unwrap();
    assert!(reduced.contains("#include \"commun/outils.hlsli\"") && !reduced.contains("inutile"), "{reduced}");
    // L'en-tête inclus, et celui qu'il inclut à son tour, suivent à la même place.
    assert!(reduit.join("commun").join("outils.hlsli").is_file() && reduit.join("commun").join("reglages.hlsli").is_file());
    let healthy = psobench(&["run", text(&reduit), "--adapter", SOFTWARE, "--out", text(&out.join("sain"))], None);
    assert!(healthy.row("flou").contains("réussi"), "{}", healthy.text);
}

#[test]
fn a_healthy_shader_has_nothing_to_reduce() {
    let out = folder("rien");
    let run = psobench(&["reduce", "shaders/vagues.cs.hlsl", "--adapter", SOFTWARE, "--out", text(&out)], None);
    assert_eq!(run.code, 2, "{}", run.text);
    assert!(run.text.contains("rien à réduire"), "{}", run.text);
}

#[test]
fn bad_arguments_are_explained() {
    for (args, message) in [
        (&["run", "dossier-qui-n-existe-pas", "--adapter", SOFTWARE][..], "n'est pas un dossier"),
        (&["reduce", "shaders", "--adapter", SOFTWARE][..], "n'est pas un fichier"),
        (&["run", "shaders", "--adapter", "carte-inconnue"][..], "aucune carte"),
        (&["run"][..], "il manque"),
        (&["import", "shaders"][..], "il manque le dossier de destination"),
        (&["import", "dossier-qui-n-existe-pas", "ailleurs"][..], "n'est pas un dossier"),
        (&["import", "shaders", "shaders"][..], "ne peut pas être le dossier source"),
    ] {
        let run = psobench(args, None);
        assert_eq!(run.code, 2, "{args:?} : {}", run.text);
        assert!(run.text.contains(message), "{args:?} : {}", run.text);
    }
}

/// Écrit les fichiers d'un projet de shaders tel qu'on en trouve ailleurs : des en-têtes partagés,
/// plusieurs points d'entrée par fichier, des macros, et des étapes que psobench ne teste pas.
fn foreign_project(root: &Path) {
    let files = [
        (
            "Common/Math.hlsli",
            "#ifndef MATH_HLSLI\n#define MATH_HLSLI\n#define GAIN 2.0\nfloat Carre(float x) { return x * x; }\nfloat Inutile(float x) { return x + 1; }\n#endif\n",
        ),
        (
            // Deux points d'entrée, et un en-tête atteint par un chemin relatif.
            "Demo/shaders.hlsl",
            "#include \"../Common/Math.hlsli\"\n\
             struct PSInput { float4 position : SV_POSITION; float2 uv : TEXCOORD; };\n\
             PSInput VSMain(float3 position : POSITION, float2 uv : TEXCOORD)\n{\n    PSInput o;\n    o.position = float4(position, 1);\n    o.uv = uv * GAIN;\n    return o;\n}\n\
             float4 PSMain(PSInput input) : SV_TARGET\n{\n    return float4(Carre(input.uv.x), 0, 0, 1);\n}\n",
        ),
        (
            // Le point d'entrée et son attribut sortent de macros. L'en-tête n'est ni à côté ni à la
            // racine : le projet d'origine réglait ce chemin dans son système de construction.
            "Post/BlurCS.hlsl",
            "#include \"Math.hlsli\"\n#define THREADS [numthreads(8, 8, 1)]\n#define ENTRY main\n\
             RWTexture2D<float4> Sortie : register(u0);\n\
             THREADS\nvoid ENTRY(uint3 id : SV_DispatchThreadID)\n{\n#ifdef RAPIDE\n    Sortie[id.xy] = GAIN;\n#else\n    Sortie[id.xy] = Carre(GAIN);\n#endif\n}\n",
        ),
        // Une variante : une macro, puis le fichier voisin.
        ("Post/BlurRapideCS.hlsl", "#define RAPIDE 1\n#include \"BlurCS.hlsl\"\n"),
        (
            "Mesh/TriangleMS.hlsl",
            "struct Sommet { float4 position : SV_Position; };\n\
             [outputtopology(\"triangle\")]\n[numthreads(1, 1, 1)]\n\
             void main(uint fil : SV_GroupThreadID, out vertices Sommet sommets[3], out indices uint3 triangles[1])\n{\n\
             \x20   SetMeshOutputCounts(3, 1);\n    sommets[fil].position = float4(fil, 0, 0, 1);\n    triangles[0] = uint3(0, 1, 2);\n}\n",
        ),
        (
            "Geo/PointsGS.hlsl",
            "struct Sommet { float4 position : SV_Position; };\n\
             [maxvertexcount(3)]\n\
             void main(point Sommet entree[1], inout TriangleStream<Sommet> sortie)\n{\n    sortie.Append(entree[0]);\n}\n",
        ),
        ("Casse/Perdu.hlsl", "#include \"nulle_part.hlsli\"\nvoid main() {}\n"),
        ("Common/Aides.hlsl", "float Moitie(float x) { return x * 0.5; }\n"),
    ];
    for (name, text) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

#[test]
fn import_turns_a_foreign_project_into_pipelines_that_run() {
    let source = folder("import-source");
    foreign_project(&source);
    let destination = folder("import-destination");

    let import = psobench(&["import", text(&source), text(&destination)], None);
    assert_eq!(import.code, 0, "{}", import.text);
    assert!(
        import.text.contains("Importés : 5 shader(s) en 4 pipeline(s) (2 calcul, 1 vertex, 1 pixel, 1 mesh, 0 amplification)"),
        "{}",
        import.text
    );
    assert!(import.text.contains("étape pas encore prise en charge (géométrie 1)"), "{}", import.text);
    assert!(import.text.contains("nulle_part.hlsli"), "{}", import.text);
    assert!(import.text.contains("Note     : 2 fichier(s)"), "{}", import.text);

    let read = |name: &str| fs::read_to_string(destination.join(name)).unwrap_or_else(|e| panic!("{name} : {e}\n{}", import.text));
    // Les deux points d'entrée du même fichier forment un pipeline, chacun avec sa directive.
    assert!(read("shaders.vs.hlsl").starts_with("// psobench: entry=VSMain\n"));
    let pixel = read("shaders.ps.hlsl");
    assert!(pixel.starts_with("// psobench: entry=PSMain\n// Importé par psobench depuis Demo/shaders.hlsl"), "{pixel}");
    assert!(pixel.contains("Carre") && !pixel.contains("VSMain(") && !pixel.contains("Inutile"), "{pixel}");
    // Un fichier autonome : plus d'#include ni de macro, et rien que le shader n'atteint pas.
    let blur = read("BlurCS.cs.hlsl");
    assert!(blur.contains("[numthreads(8, 8, 1)]") && blur.contains("Carre(2.0)"), "{blur}");
    assert!(!blur.contains("#include") && !blur.contains("GAIN") && !blur.contains("Inutile"), "{blur}");
    assert!(!read("BlurRapideCS.cs.hlsl").contains("Carre"), "la variante ne garde pas ce qu'elle n'utilise plus");
    assert!(read("TriangleMS.mesh.hlsl").contains("SetMeshOutputCounts(3, 1);"));

    let report: serde_json::Value = serde_json::from_slice(&fs::read(destination.join("import.json")).unwrap()).unwrap();
    let reasons: Vec<(&str, &str)> =
        report["skipped"].as_array().unwrap().iter().map(|s| (s["source"].as_str().unwrap(), s["reason"].as_str().unwrap())).collect();
    assert_eq!(reasons, [("Casse/Perdu.hlsl", "preprocess"), ("Common/Aides.hlsl", "no_entry"), ("Geo/PointsGS.hlsl", "unsupported_stage")]);

    // Ce que l'import a écrit, `run` le lit tel quel.
    let out = folder("import-banc");
    let run = psobench(&["run", text(&destination), "--adapter", SOFTWARE, "--out", text(&out)], None);
    assert_eq!(run.code, 0, "{}", run.text);
    for pipeline in ["BlurCS", "BlurRapideCS", "shaders"] {
        assert!(run.row(pipeline).contains("réussi"), "{}", run.text);
    }
    assert!(!run.row("shaders").contains("généré"), "un vrai vertex shader accompagne le pixel shader : {}", run.text);
    assert!(created_or_unsupported(run.row("TriangleMS")), "{}", run.text);
}

#[test]
fn import_replaces_what_it_wrote_and_touches_nothing_else() {
    let source = folder("reimport-source");
    foreign_project(&source);
    let destination = folder("reimport-destination");
    assert_eq!(psobench(&["import", text(&source), text(&destination)], None).code, 0);
    assert!(destination.join("BlurRapideCS.cs.hlsl").is_file());

    // Un fichier disparu de la source disparaît de la destination au prochain import.
    fs::remove_file(source.join("Post/BlurRapideCS.hlsl")).unwrap();
    let again = psobench(&["import", text(&source), text(&destination)], None);
    assert_eq!(again.code, 0, "{}", again.text);
    assert!(!destination.join("BlurRapideCS.cs.hlsl").exists() && destination.join("BlurCS.cs.hlsl").is_file(), "{}", again.text);

    // Un dossier qui contient autre chose n'est pas une destination : rien n'y est écrit ni effacé.
    let occupied = folder("reimport-occupe");
    fs::write(occupied.join("notes.txt"), "à garder").unwrap();
    let refused = psobench(&["import", text(&source), text(&occupied)], None);
    assert_eq!(refused.code, 2, "{}", refused.text);
    assert!(refused.text.contains("n'est pas vide"), "{}", refused.text);
    assert_eq!(fs::read_dir(&occupied).unwrap().count(), 1);
}

/// Un mesh shader d'un triangle, avec une sortie par sommet et une sortie par primitive.
/// `inputs` : ce qui précède ses sorties dans la liste de ses paramètres.
fn mesh_shader(inputs: &str) -> String {
    format!(
        "struct Sommet {{ float4 position : SV_Position; float2 uv : TEXCOORD0; }};\n\
         struct Face {{ float3 teinte : COLOR0; }};\n\
         struct Charge {{ uint dalle; }};\n\
         [outputtopology(\"triangle\")]\n[numthreads(1, 1, 1)]\n\
         void main({inputs}out vertices Sommet sommets[3], out indices uint3 triangles[1], out primitives Face faces[1])\n{{\n\
         \x20   SetMeshOutputCounts(3, 1);\n\
         \x20   for (uint i = 0; i < 3; i++)\n    {{\n        sommets[i].position = float4(i, 0, 0, 1);\n        sommets[i].uv = i;\n    }}\n\
         \x20   triangles[0] = uint3(0, 1, 2);\n    faces[0].teinte = 1;\n}}\n"
    )
}

#[test]
fn a_mesh_pipeline_takes_its_amplification_stage_and_a_real_or_generated_pixel_shader() {
    const AMPLIFICATION: &str =
        "struct Charge { uint dalle; };\n[numthreads(1, 1, 1)]\nvoid main()\n{\n    Charge charge;\n    charge.dalle = 3;\n    DispatchMesh(1, 1, 1, charge);\n}\n";
    let shaders = folder("maillage-shaders");
    let write = |name: &str, text: &str| fs::write(shaders.join(name), text).unwrap();
    write("seul.mesh.hlsl", &mesh_shader(""));
    // Ce pixel shader lit une sortie par sommet et une sortie par primitive.
    write("paire.mesh.hlsl", &mesh_shader(""));
    write("paire.ps.hlsl", "float4 main(float4 p : SV_Position, float2 uv : TEXCOORD0, float3 teinte : COLOR0) : SV_Target\n{\n    return float4(teinte * uv.x, 1);\n}\n");
    // Celui-ci demande une entrée que le mesh shader ne sort pas.
    write("delie.mesh.hlsl", &mesh_shader(""));
    write("delie.ps.hlsl", "float4 main(float4 p : SV_Position, float3 n : NORMAL) : SV_Target\n{\n    return float4(n, 1);\n}\n");
    write("lance.as.hlsl", AMPLIFICATION);
    write("lance.mesh.hlsl", &mesh_shader("in payload Charge charge, "));
    write("orpheline.as.hlsl", AMPLIFICATION);
    // Une position et rien d'autre : une passe d'ombre.
    const SHADOW: &str = "[outputtopology(\"triangle\")]\n[numthreads(3, 1, 1)]\n\
        void main(uint fil : SV_GroupThreadID, out vertices float4 sommets[3] : SV_Position, out indices uint3 triangles[1])\n{\n\
        \x20   SetMeshOutputCounts(3, 1);\n    sommets[fil] = float4(fil, 0, 0, 1);\n    triangles[0] = uint3(0, 1, 2);\n}\n";
    write("ombre.mesh.hlsl", SHADOW);

    let out = folder("maillage");
    let run = psobench(&["run", text(&shaders), "--adapter", SOFTWARE, "--out", text(&out)], None);
    assert_eq!(run.code, 0, "{}", run.text);
    assert!(run.text.contains("orpheline.as.hlsl : une étape d'amplification attend un mesh shader"), "{}", run.text);
    assert!(run.text.contains("(5 pipeline(s)"), "{}", run.text);

    // Tout est préparé avant la carte, qu'elle connaisse ou non les mesh shaders.
    let generated = fs::read_to_string(out.join("seul").join("ps_genere.hlsl")).unwrap();
    assert!(generated.contains("float2 v1 : TEXCOORD0;") && !generated.contains("COLOR"), "les sorties par sommet, elles seules : {generated}");
    assert!(!out.join("paire").join("ps_genere.hlsl").exists());
    for file in ["as.dxil", "ms.dxil", "ps.dxil", "racine.bin"] {
        assert!(out.join("lance").join(file).is_file(), "{file}");
    }
    let job = |pipeline: &str| -> serde_json::Value { serde_json::from_slice(&fs::read(out.join(pipeline).join("job.json")).unwrap()).unwrap() };
    assert_eq!(job("lance")["kind"], "mesh");
    assert!(job("lance")["ps"].is_string() && job("lance")["rt_formats"].as_array().is_some_and(|formats| formats.len() == 1));
    // Aucun pixel shader, aucune cible de rendu : il ne reste que la profondeur.
    assert!(job("ombre")["ps"].is_null() && job("ombre")["rt_formats"].as_array().is_some_and(|formats| formats.is_empty()));
    assert!(run.row("ombre").contains("sans pixel shader, profondeur seule"), "{}", run.text);

    for pipeline in ["seul", "paire", "delie", "lance", "ombre"] {
        assert!(run.row(pipeline).contains("maillage   "), "{}", run.text);
    }
    if run.text.contains("ne prend pas en charge les mesh shaders") {
        assert!(run.text.contains("Bilan : 0 réussi(s), 5 non tenté(s)"), "{}", run.text);
        return;
    }
    assert!(run.row("seul").contains("réussi") && run.row("seul").contains("pixel shader généré"), "{}", run.text);
    assert!(run.row("paire").contains("réussi") && !run.row("paire").contains("généré"), "{}", run.text);
    assert!(run.row("lance").contains("réussi"), "{}", run.text);
    assert!(run.row("ombre").contains("réussi"), "{}", run.text);
    let refused = run.row("delie");
    assert!(refused.contains("refusé") && refused.contains("E_INVALIDARG"), "{refused}");
    assert!(refused.contains("les sorties du mesh shader ne couvrent pas les entrées du pixel shader"), "{refused}");
}
