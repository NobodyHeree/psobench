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

const SIMPLE: &str = "RWStructuredBuffer<uint> Sortie : register(u0);\n[numthreads(1, 1, 1)]\nvoid main(uint3 id : SV_DispatchThreadID)\n{\n    Sortie[id.x] = id.x;\n}\n";

#[test]
fn the_examples_are_tried_one_by_one_and_reported() {
    let out = folder("exemples");
    let run = psobench(&["run", "shaders", "--adapter", SOFTWARE, "--out", text(&out)], None);
    assert_eq!(run.code, 0, "{}", run.text);
    assert!(run.row("triangle").contains("réussi"), "{}", run.text);
    assert!(run.row("vagues").contains("réussi"), "{}", run.text);

    let report: serde_json::Value = serde_json::from_slice(&fs::read(out.join("rapport.json")).unwrap()).unwrap();
    let results = report["results"].as_array().unwrap();
    assert_eq!(results.len(), 6);
    assert!(results.iter().any(|r| r["name"] == "triangle" && r["signature"] == "ok"));
    assert!(report["entry_salt"].is_string(), "le cache est contourné par défaut");
    assert!(out.join("triangle").join("job.json").is_file(), "de quoi rejouer chaque pipeline");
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
    ] {
        let run = psobench(args, None);
        assert_eq!(run.code, 2, "{args:?} : {}", run.text);
        assert!(run.text.contains(message), "{args:?} : {}", run.text);
    }
}
