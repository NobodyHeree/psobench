//! Réduction d'un shader fautif : retirer des lignes tant que le défaut reste le même.
//!
//! Un shader de mille lignes qui fait planter un pilote ne dit pas où est le problème.
//! Les vingt lignes qui suffisent à le faire planter, si.

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use crate::plan::{self, Pipeline, Stage};
use crate::report::{main_line, Status};
use crate::{runner, Options, Session};

/// Dit si le défaut est toujours là quand il ne reste que ces lignes (par leur rang dans la source).
type Test<'a> = dyn FnMut(&[usize]) -> bool + 'a;

/// Une ligne que la réduction ne retire jamais : les réglages de psobench.
fn pinned(line: &str) -> bool {
    line.trim_start().strip_prefix("//").is_some_and(|rest| rest.trim_start().starts_with("psobench:"))
}

/// Une ligne qui ne porte aucun code.
fn noise(line: &str) -> bool {
    let line = line.trim();
    line.is_empty() || line.starts_with("//")
}

/// Le code d'une ligne, sans son commentaire de fin.
fn code(line: &str) -> &str {
    line.split("//").next().unwrap_or("")
}

/// `kept` sans les positions `from..to`. Une ligne de réglages reste, où qu'elle soit.
fn without(lines: &[String], kept: &[usize], from: usize, to: usize) -> Vec<usize> {
    kept.iter().enumerate().filter(|&(position, &line)| position < from || position >= to || pinned(&lines[line])).map(|(_, &line)| line).collect()
}

/// Les blocs entre accolades, par la position de leurs deux accolades dans `kept`, du plus grand au plus petit.
fn blocks(lines: &[String], kept: &[usize]) -> Vec<(usize, usize)> {
    let mut open = Vec::new();
    let mut found = Vec::new();
    for (position, &line) in kept.iter().enumerate() {
        for character in code(&lines[line]).chars() {
            match character {
                '{' => open.push(position),
                '}' => {
                    if let Some(start) = open.pop() {
                        found.push((start, position));
                    }
                }
                _ => {}
            }
        }
    }
    found.sort_by_key(|&(start, end)| (std::cmp::Reverse(end - start), start));
    found.dedup();
    found
}

/// Retire des tranches de lignes voisines, de la moitié de la source jusqu'à la ligne seule.
fn chunk_pass(lines: &[String], mut kept: Vec<usize>, test: &mut Test) -> Vec<usize> {
    let mut size = (kept.len() / 2).max(1);
    loop {
        let mut start = 0;
        while start < kept.len() {
            let end = (start + size).min(kept.len());
            let candidate = without(lines, &kept, start, end);
            if candidate.len() < kept.len() && test(&candidate) {
                // Ce qui suivait la tranche a pris sa place : on réessaie au même endroit.
                kept = candidate;
            } else {
                start = end;
            }
        }
        if size == 1 {
            return kept;
        }
        size /= 2;
    }
}

/// Travaille bloc par bloc, ce que les tranches ne savent pas faire : dans `if (c) { x; }`
/// écrit sur quatre lignes, aucune ligne ne peut partir seule.
///
/// Pour chaque bloc, du plus coûteux au moins coûteux à garder : le retirer en entier, avec
/// puis sans son en-tête ; sinon retirer ses accolades et garder son contenu, avec puis sans
/// son en-tête.
fn block_pass(lines: &[String], mut kept: Vec<usize>, test: &mut Test) -> Vec<usize> {
    let mut index = 0;
    loop {
        let Some(&(open, close)) = blocks(lines, &kept).get(index) else {
            return kept;
        };
        // L'en-tête du bloc est sur la ligne de l'accolade, ou sur celle d'avant quand l'accolade est seule.
        let alone = code(&lines[kept[open]]).trim_start().starts_with('{');
        let header = if alone && open > 0 { open - 1 } else { open };
        let mut attempts: Vec<Vec<usize>> = vec![(header..=close).collect(), (open..=close).collect(), vec![header, open, close], vec![open, close]];
        for positions in &mut attempts {
            positions.dedup();
        }
        let mut seen: Vec<&Vec<usize>> = Vec::new();
        let mut removed = false;
        for positions in &attempts {
            if seen.contains(&positions) {
                continue;
            }
            seen.push(positions);
            let candidate: Vec<usize> = kept
                .iter()
                .enumerate()
                .filter(|&(position, &line)| !positions.contains(&position) || pinned(&lines[line]))
                .map(|(_, &line)| line)
                .collect();
            if candidate.len() < kept.len() && test(&candidate) {
                kept = candidate;
                removed = true;
                break;
            }
        }
        // Après un retrait, la liste des blocs a changé : le bloc suivant a pris ce rang.
        if !removed {
            index += 1;
        }
    }
}

/// Les rangs des lignes qui suffisent au défaut. À la fin, plus aucune ligne ni aucun bloc
/// ne peut partir seul. `pass_done` reçoit le numéro de chaque passe et ce qu'il reste de lignes.
pub fn minimize(lines: &[String], test: &mut Test, pass_done: &mut dyn FnMut(usize, usize)) -> Vec<usize> {
    let mut kept: Vec<usize> = (0..lines.len()).collect();

    // Les lignes vides et les commentaires d'abord, d'un seul coup.
    let quiet: Vec<usize> = kept.iter().copied().filter(|&line| pinned(&lines[line]) || !noise(&lines[line])).collect();
    if quiet.len() < kept.len() && test(&quiet) {
        kept = quiet;
    }

    for pass in 1.. {
        let before = kept.len();
        kept = chunk_pass(lines, kept, test);
        kept = block_pass(lines, kept, test);
        pass_done(pass, kept.len());
        if kept.len() == before {
            break;
        }
    }
    kept
}

fn join(lines: &[String], kept: &[usize]) -> String {
    let mut text = String::new();
    for &line in kept {
        text += &lines[line];
        text.push('\n');
    }
    text
}

/// Le pipeline dont ce fichier est une étape.
fn pipeline_of(pipelines: Vec<Pipeline>, file: &Path) -> Option<(Pipeline, Stage)> {
    let wanted = std::fs::canonicalize(file).ok()?;
    pipelines.into_iter().find_map(|pipeline| {
        let stage = pipeline.sources().find(|s| std::fs::canonicalize(&s.path).is_ok_and(|path| path == wanted))?.stage;
        Some((pipeline, stage))
    })
}

/// Le fichier qu'une ligne `#include "..."` demande.
fn included(line: &str) -> Option<&str> {
    let directive = line.trim_start().strip_prefix('#')?.trim_start().strip_prefix("include")?;
    directive.trim_start().strip_prefix('"')?.split('"').next()
}

/// Les en-têtes qu'un texte inclut, et ceux qu'ils incluent à leur tour, tels qu'on les trouve
/// sous `root`. `within` : le sous-dossier du fichier qui inclut, d'où partent ses chemins.
///
/// Un en-tête pris hors de `root` (`../commun.hlsli`, chemin absolu) n'y figure pas.
fn headers(root: &Path, within: &Path, text: &str, into: &mut BTreeSet<PathBuf>) {
    for name in text.lines().filter_map(included) {
        let relative = within.join(name);
        if !relative.components().all(|part| matches!(part, Component::Normal(_))) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(&relative)) else { continue };
        if into.insert(relative.clone()) {
            headers(root, relative.parent().unwrap_or(Path::new("")), &text, into);
        }
    }
}

pub fn command(options: &Options, session: &Session) -> Result<ExitCode, String> {
    let file = &options.path;
    if !file.is_file() {
        return Err(format!("{} n'est pas un fichier", file.display()));
    }
    let dir = file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let (pipelines, _) = plan::discover(dir)?;
    let (mut pipeline, stage) = pipeline_of(pipelines, file)
        .ok_or_else(|| format!("{} n'est pas un shader reconnu (nomme-le .cs.hlsl, .vs.hlsl, .ps.hlsl, .mesh.hlsl ou .as.hlsl)", file.display()))?;
    std::fs::create_dir_all(&options.out).map_err(|e| format!("{} : {e}", options.out.display()))?;

    session.describe();
    let context = session.context(options);
    let timeout = Duration::from_secs(options.timeout);
    let original = pipeline.clone();
    let lines: Vec<String> = pipeline.source_mut(stage).map(|s| s.text.lines().map(str::to_string).collect()).unwrap_or_default();

    // Le défaut de départ : c'est lui, et lui seul, que la réduction doit garder.
    let baseline = match plan::prepare(&context, &pipeline) {
        Ok(prepared) => runner::execute(&session.exe, &prepared, timeout, session.simulation.as_ref()).row,
        Err(message) => return Err(format!("ce shader ne compile pas : {}", main_line(&message))),
    };
    println!("Shader  : {} ({} ligne(s))", file.display(), lines.len());
    println!("Défaut  : {} {}", baseline.status.label(), baseline.detail);
    if !matches!(baseline.status, Status::Crashed | Status::Hung | Status::Lost | Status::Refused) {
        return Err(format!("rien à réduire : ce pipeline est « {} »", baseline.status.label()));
    }
    if baseline.status == Status::Hung {
        println!(
            "Note    : chaque essai qui reproduit le blocage attend le délai de {} s. Baisse --timeout si le blocage est franc.",
            timeout.as_secs()
        );
    }
    println!();

    let mut known: HashMap<String, bool> = HashMap::new();
    let (mut tests, mut on_card) = (0usize, 0usize);
    // `again` : refaire l'essai même si cette source a déjà été vue.
    let mut same_fault = |pipeline: &mut Pipeline, text: String, again: bool| -> bool {
        if let Some(&answer) = known.get(&text).filter(|_| !again) {
            return answer;
        }
        tests += 1;
        if let Some(source) = pipeline.source_mut(stage) {
            source.text = text.clone();
        }
        // La plupart des essais s'arrêtent à dxc : une source amputée compile rarement.
        let answer = match plan::prepare(&context, pipeline) {
            Ok(prepared) => {
                on_card += 1;
                runner::execute(&session.exe, &prepared, timeout, session.simulation.as_ref()).row.signature == baseline.signature
            }
            Err(_) => false,
        };
        known.insert(text, answer);
        answer
    };

    let kept = minimize(&lines, &mut |kept| same_fault(&mut pipeline, join(&lines, kept), false), &mut |pass, count| {
        println!("  passe {pass} : {count} ligne(s)")
    });
    let reduced = join(&lines, &kept);

    // Un dernier essai sur le résultat : un défaut qui ne revient pas à chaque fois fausse toute la réduction.
    let confirmed = same_fault(&mut pipeline, reduced.clone(), true);

    // Un dossier que psobench sait relire : le shader réduit, les autres étapes telles quelles,
    // et les en-têtes que les unes et les autres incluent encore.
    let folder = options.out.join("reduit");
    std::fs::create_dir_all(&folder).map_err(|e| format!("{} : {e}", folder.display()))?;
    let mut written = folder.clone();
    let mut shared = BTreeSet::new();
    for source in original.sources() {
        let Some(name) = source.path.file_name() else { continue };
        let path = folder.join(name);
        let text = if source.stage == stage { &reduced } else { &source.text };
        std::fs::write(&path, text).map_err(|e| format!("{} : {e}", path.display()))?;
        headers(dir, Path::new(""), text, &mut shared);
        if source.stage == stage {
            written = path;
        }
    }
    for header in &shared {
        let path = folder.join(header);
        let copied = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::copy(dir.join(header), &path));
        copied.map_err(|e| format!("{} : {e}", path.display()))?;
    }

    println!();
    if kept.len() == lines.len() {
        println!("Aucune ligne ne peut partir : ce shader est déjà au plus court pour ce défaut.");
    }
    println!("Shader réduit : {} ({} ligne(s) au lieu de {})", written.display(), kept.len(), lines.len());
    println!("Essais        : {tests}, dont {on_card} sur la carte");
    if !confirmed {
        println!("Attention     : rejoué une dernière fois, le shader réduit n'a pas reproduit le défaut. Celui-ci ne revient sans doute pas à chaque fois.");
        return Ok(ExitCode::FAILURE);
    }
    println!("Rejouer       : psobench run \"{}\"", folder.display());
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_quoted_include_names_a_header_to_take_along() {
        assert_eq!(included("#include \"outils.hlsli\""), Some("outils.hlsli"));
        assert_eq!(included("  #  include   \"commun/outils.hlsli\" // les outils"), Some("commun/outils.hlsli"));
        assert_eq!(included("#include <d3d12.hlsli>"), None);
        assert_eq!(included("// #include \"ancien.hlsli\""), None);
        assert_eq!(included("#define include \"rien\""), None);
    }

    #[test]
    fn headers_are_followed_from_the_folder_of_the_file_that_includes_them() {
        let root = std::env::temp_dir().join(format!("psobench-test-{}-entetes", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("commun")).unwrap();
        std::fs::write(root.join("commun").join("outils.hlsli"), "#include \"reglages.hlsli\"\n#include \"outils.hlsli\"\n").unwrap();
        std::fs::write(root.join("commun").join("reglages.hlsli"), "#define GAIN 2.0\n").unwrap();

        let mut found = BTreeSet::new();
        let text = "#include \"commun/outils.hlsli\"\n#include \"absent.hlsli\"\n#include \"../ailleurs.hlsli\"\n";
        headers(&root, Path::new(""), text, &mut found);
        // reglages.hlsli est cherché à côté de outils.hlsli, qui s'inclut lui-même sans tourner en rond.
        assert_eq!(found.into_iter().collect::<Vec<_>>(), [Path::new("commun").join("outils.hlsli"), Path::new("commun").join("reglages.hlsli")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|l| l.to_string()).collect()
    }

    /// Réduit avec un critère donné sur le texte restant, et rend ce texte.
    fn reduced(source: &[&str], mut wanted: impl FnMut(&[&str]) -> bool) -> (Vec<String>, usize) {
        let source = lines(source);
        let mut tests = 0;
        let kept = minimize(
            &source,
            &mut |kept| {
                tests += 1;
                let text: Vec<&str> = kept.iter().map(|&i| source[i].as_str()).collect();
                wanted(&text)
            },
            &mut |_, _| {},
        );
        (kept.iter().map(|&i| source[i].clone()).collect(), tests)
    }

    fn balanced(text: &[&str]) -> bool {
        let mut depth = 0i32;
        for character in text.iter().flat_map(|l| l.chars()) {
            match character {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            if depth < 0 {
                return false;
            }
        }
        depth == 0
    }

    #[test]
    fn only_the_lines_the_fault_needs_remain() {
        let source: Vec<String> = (0..40).map(|i| format!("ligne {i}")).collect();
        let source: Vec<&str> = source.iter().map(String::as_str).collect();
        let (left, tests) = reduced(&source, |text| text.contains(&"ligne 7") && text.contains(&"ligne 31"));
        assert_eq!(left, ["ligne 7", "ligne 31"]);
        assert!(tests < 60, "{tests} essais pour 40 lignes");
    }

    #[test]
    fn blank_lines_and_comments_go_first_and_together() {
        let mut first = None;
        let (left, _) = reduced(&["// titre", "", "a", "  // détail", "b", ""], |text| {
            first.get_or_insert_with(|| text.join("|"));
            text.contains(&"a") && text.contains(&"b")
        });
        assert_eq!(left, ["a", "b"]);
        assert_eq!(first.as_deref(), Some("a|b"), "le premier essai retire tout ce qui n'est pas du code");
    }

    #[test]
    fn a_settings_line_is_never_removed() {
        let (left, _) = reduced(&["// psobench: entry=CSMain", "a", "//psobench: sm=6_5", "b"], |text| text.contains(&"a"));
        assert_eq!(left, ["// psobench: entry=CSMain", "a", "//psobench: sm=6_5"]);
    }

    #[test]
    fn a_whole_block_goes_when_none_of_its_lines_can_go_alone() {
        // Le bloc ne tient que complet : en-tête, accolades et corps partent ensemble ou pas du tout.
        let block = ["if (c)", "{", "p;", "}"];
        let whole_or_absent = |text: &[&str]| {
            let present = block.iter().filter(|l| text.contains(l)).count();
            present == 0 || present == block.len()
        };
        let (left, _) = reduced(&["if (c)", "{", "p;", "}", "GARDE"], |text| text.contains(&"GARDE") && whole_or_absent(text));
        assert_eq!(left, ["GARDE"]);
    }

    #[test]
    fn nested_and_same_line_braces_are_handled() {
        let source = ["void f() {", "  for (;;) {", "    x;", "  }", "}", "void main()", "{", "  GARDE;", "  if (a) { y; }", "}"];
        // Comme pour un compilateur : des accolades appariées, et une fonction suivie de son corps.
        let compiles = |text: &[&str]| balanced(text) && text.windows(2).any(|pair| pair == ["void main()", "{"]);
        let (left, _) = reduced(&source, |text| compiles(text) && text.contains(&"  GARDE;"));
        assert_eq!(left, ["void main()", "{", "  GARDE;", "}"]);
    }

    #[test]
    fn braces_go_when_only_their_content_matters() {
        // Le contenu doit rester entre une paire d'accolades au moins, en plus de celles de la
        // boucle : la boucle part, et des trois paires il n'en reste qu'une.
        let source = ["void main()", "{", "  for (;;)", "  {", "    {", "      GARDE;", "    }", "  }", "}"];
        let well_formed = |text: &[&str]| {
            let headers = text.iter().filter(|l| l.contains("for")).count();
            let opened = text.iter().filter(|l| l.trim() == "{").count();
            balanced(text) && text.contains(&"void main()") && text.contains(&"      GARDE;") && opened > headers
        };
        let (left, _) = reduced(&source, well_formed);
        assert_eq!(left.len(), 4, "{left:?}");
        assert_eq!((left[0].as_str(), left[2].as_str()), ("void main()", "      GARDE;"));
        assert_eq!((left[1].trim(), left[3].trim()), ("{", "}"));
    }

    #[test]
    fn nothing_goes_when_every_line_matters() {
        let source = ["a", "b", "c"];
        let (left, _) = reduced(&source, |text| text.len() == 3);
        assert_eq!(left, source);
    }

    #[test]
    fn blocks_are_found_largest_first_and_comments_do_not_count() {
        let source = lines(&["a {", "  b { c; }", "  // }", "  d", "  {", "    e;", "  }", "}"]);
        let kept: Vec<usize> = (0..source.len()).collect();
        assert_eq!(blocks(&source, &kept), [(0, 7), (4, 6), (1, 1)]);
        assert_eq!(code("x = 1; // { pas du code"), "x = 1; ");
    }

    #[test]
    fn removing_positions_spares_settings_lines() {
        let source = lines(&["a", "// psobench: sm=6_5", "b", "c"]);
        assert_eq!(without(&source, &[0, 1, 2, 3], 0, 3), [1, 3]);
        assert_eq!(without(&source, &[0, 2, 3], 1, 2), [0, 3]);
    }
}
