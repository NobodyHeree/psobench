//! Lecture légère d'une source HLSL déjà prétraitée : fonctions, structures et sémantiques.
//!
//! Ce n'est pas un compilateur. Il s'agit de reconnaître les points d'entrée d'un fichier et de
//! retirer les fonctions qui ne servent pas. dxc tranche ensuite, en compilant le résultat.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Ident,
    Number,
    Text,
    /// `::`, pour ne pas le confondre avec le `:` d'une sémantique.
    Scope,
    Punct(u8),
}

#[derive(Clone, Copy, Debug)]
struct Token<'a> {
    kind: Kind,
    text: &'a str,
    /// Position du premier octet dans la source.
    at: usize,
}

impl<'a> Token<'a> {
    fn is(&self, punct: u8) -> bool {
        self.kind == Kind::Punct(punct)
    }

    fn ident(&self) -> Option<&'a str> {
        (self.kind == Kind::Ident).then_some(self.text)
    }
}

/// Les jetons d'une source, sans commentaires ni directives (`#line`, `#pragma`).
fn lex(source: &str) -> Vec<Token<'_>> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut fresh_line = true;
    while i < bytes.len() {
        let c = bytes[i];
        let start = i;
        if c == b'\n' {
            fresh_line = true;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let next = bytes.get(i + 1).copied();
        let line_comment = c == b'/' && next == Some(b'/');
        if line_comment || (c == b'#' && fresh_line) {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        fresh_line = false;
        if c == b'/' && next == Some(b'*') {
            i = source[i + 2..].find("*/").map_or(bytes.len(), |end| i + 2 + end + 2);
            continue;
        }
        let kind = if c == b'"' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                i += if bytes[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(bytes.len());
            Kind::Text
        } else if c.is_ascii_alphabetic() || c == b'_' {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            Kind::Ident
        } else if c.is_ascii_digit() || (c == b'.' && next.is_some_and(|n| n.is_ascii_digit())) {
            let hexadecimal = c == b'0' && matches!(next, Some(b'x' | b'X'));
            while i < bytes.len() {
                let b = bytes[i];
                let exponent_sign = !hexadecimal && matches!(b, b'+' | b'-') && matches!(bytes[i - 1], b'e' | b'E');
                if !(b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || exponent_sign) {
                    break;
                }
                i += 1;
            }
            Kind::Number
        } else if c == b':' && next == Some(b':') {
            i += 2;
            Kind::Scope
        } else {
            // Un caractère entier, même hors ASCII.
            i += source[i..].chars().next().map_or(1, char::len_utf8);
            Kind::Punct(c)
        };
        tokens.push(Token { kind, text: &source[start..i], at: start });
    }
    tokens
}

/// L'indice du crochet fermant qui répond à celui de `open`, ou le dernier jeton s'il manque.
fn matching(tokens: &[Token], open: usize) -> usize {
    let (opening, closing) = match tokens[open].kind {
        Kind::Punct(b'(') => (b'(', b')'),
        Kind::Punct(b'[') => (b'[', b']'),
        Kind::Punct(b'<') => (b'<', b'>'),
        _ => (b'{', b'}'),
    };
    let mut depth = 0usize;
    for (i, token) in tokens.iter().enumerate().skip(open) {
        if token.is(opening) {
            depth += 1;
        } else if token.is(closing) {
            depth -= 1;
            if depth == 0 {
                return i;
            }
        }
    }
    tokens.len() - 1
}

/// Une sémantique sans son indice, en majuscules : `SV_Target1` et `sv_target` disent la même chose.
fn normalize(semantic: &str) -> String {
    semantic.trim_end_matches(|c: char| c.is_ascii_digit()).to_ascii_uppercase()
}

/// Les mots qui précèdent un type sans en être un.
fn is_modifier(word: &str) -> bool {
    matches!(
        word,
        "in" | "out"
            | "inout"
            | "uniform"
            | "const"
            | "static"
            | "precise"
            | "nointerpolation"
            | "linear"
            | "centroid"
            | "noperspective"
            | "sample"
            | "row_major"
            | "column_major"
            | "point"
            | "line"
            | "triangle"
            | "lineadj"
            | "triangleadj"
    )
}

#[derive(Debug)]
struct Attribute {
    /// En minuscules : `numthreads`, `shader`...
    name: String,
    arguments: Vec<String>,
}

#[derive(Debug)]
struct Param {
    type_name: String,
    semantic: Option<String>,
    input: bool,
    output: bool,
}

#[derive(Debug, Default)]
struct Struct {
    bases: Vec<String>,
    /// Le type de chaque champ et sa sémantique.
    fields: Vec<(String, Option<String>)>,
}

#[derive(Debug)]
struct Function {
    name: String,
    attributes: Vec<Attribute>,
    return_type: String,
    return_semantic: Option<String>,
    params: Vec<Param>,
    template: bool,
    /// Les octets de la définition dans la source, attributs compris.
    span: Range<usize>,
    /// Tout identifiant de la définition : ce dont elle peut avoir besoin.
    mentions: HashSet<String>,
    /// Les fonctions qu'elle appelle.
    calls: HashSet<String>,
}

/// L'étape d'un point d'entrée. `Unsupported` : une étape que psobench ne sait pas encore tester.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Compute,
    Vertex,
    Pixel,
    Mesh,
    Amplification,
    Unsupported(&'static str),
}

impl Role {
    /// Une étape qui ne se reconnaît parfois qu'à son nom. Un mesh shader ou une étape
    /// d'amplification portent toujours un attribut : leur nom ne sert qu'à les apparier.
    fn guides(&self) -> bool {
        matches!(self, Role::Compute | Role::Vertex | Role::Pixel)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub role: Role,
}

/// Ce qu'un fichier prétraité contient, vu d'assez haut pour y trouver les points d'entrée.
#[derive(Debug, Default)]
pub struct Unit {
    functions: Vec<Function>,
    structs: HashMap<String, Struct>,
    /// Identifiants vus hors des fonctions : variables globales, structures et leurs méthodes.
    outside: HashSet<String>,
    /// Parmi eux, ceux qui sont appelés.
    outside_calls: HashSet<String>,
}

/// Le type et la sémantique d'un paramètre, `None` pour une liste vide.
fn parameter(tokens: &[Token]) -> Option<Param> {
    let (mut type_name, mut semantic) = (None, None);
    let (mut input, mut output) = (true, false);
    for (i, token) in tokens.iter().enumerate() {
        if token.is(b'=') {
            break;
        }
        if token.is(b':') {
            semantic = tokens.get(i + 1).and_then(Token::ident).map(str::to_string);
            break;
        }
        match token.ident() {
            Some("out") => (input, output) = (false, true),
            Some("inout") => (input, output) = (true, true),
            Some(word) if type_name.is_none() && !is_modifier(word) => type_name = Some(word.to_string()),
            _ => {}
        }
    }
    Some(Param { type_name: type_name?, semantic, input, output })
}

fn parameters(tokens: &[Token]) -> Vec<Param> {
    let mut params = Vec::new();
    let (mut depth, mut first) = (0usize, 0);
    for i in 0..=tokens.len() {
        if let Some(token) = tokens.get(i) {
            match token.kind {
                Kind::Punct(b'(' | b'[') => depth += 1,
                Kind::Punct(b'<') if i > 0 && tokens[i - 1].kind == Kind::Ident => depth += 1,
                Kind::Punct(b')' | b']' | b'>') => depth = depth.saturating_sub(1),
                _ => {}
            }
            if depth != 0 || !token.is(b',') {
                continue;
            }
        }
        params.extend(parameter(&tokens[first..i]));
        first = i + 1;
    }
    params
}

/// Ce qui précède le corps d'une fonction dont la parenthèse ouvrante est en `open`. Rend aussi
/// l'indice du jeton qui suit la signature : `{` pour une définition, `;` pour une déclaration.
fn signature(tokens: &[Token], start: usize, open: usize, close: usize) -> Option<(Function, usize)> {
    let name = tokens.get(open.checked_sub(1)?)?.ident()?;

    let mut attributes = Vec::new();
    let mut at = start;
    while at < open && tokens[at].is(b'[') {
        let end = matching(tokens, at);
        if let Some(attribute) = tokens.get(at + 1).and_then(Token::ident) {
            let arguments = tokens
                .get(at + 2..end)
                .unwrap_or_default()
                .iter()
                .filter(|t| matches!(t.kind, Kind::Ident | Kind::Number | Kind::Text))
                .map(|t| t.text.trim_matches('"').to_string())
                .collect();
            attributes.push(Attribute { name: attribute.to_ascii_lowercase(), arguments });
        }
        at = end + 1;
    }

    // Le type de retour : des mots, rien qui ressemble à une expression ou à une liaison.
    let returned = tokens.get(at..open - 1)?;
    let plain = |t: &Token| matches!(t.kind, Kind::Ident | Kind::Number | Kind::Scope | Kind::Punct(b'<' | b'>' | b','));
    if returned.is_empty() || !returned.iter().all(plain) {
        return None;
    }
    let mut angles = 0usize;
    let mut return_type = "";
    for token in returned.iter().rev() {
        match token.kind {
            Kind::Punct(b'>') => angles += 1,
            Kind::Punct(b'<') => angles = angles.saturating_sub(1),
            Kind::Ident if angles == 0 => {
                return_type = token.text;
                break;
            }
            _ => {}
        }
    }

    let mut after = close + 1;
    let mut return_semantic = None;
    if tokens.get(after).is_some_and(|t| t.is(b':')) {
        if let Some(semantic) = tokens.get(after + 1).and_then(Token::ident) {
            return_semantic = Some(semantic.to_string());
            after += 2;
        }
    }
    let function = Function {
        name: name.to_string(),
        attributes,
        return_type: return_type.to_string(),
        return_semantic,
        params: parameters(tokens.get(open + 1..close).unwrap_or_default()),
        template: false,
        span: 0..0,
        mentions: HashSet::new(),
        calls: HashSet::new(),
    };
    Some((function, after))
}

/// Lit une structure à partir de son mot-clé. Rend l'indice du jeton qui suit ce qui a été lu.
fn structure(tokens: &[Token], at: usize, structs: &mut HashMap<String, Struct>) -> usize {
    let mut i = at + 1;
    let name = tokens.get(i).and_then(Token::ident);
    if name.is_some() {
        i += 1;
    }
    let mut found = Struct::default();
    if tokens.get(i).is_some_and(|t| t.is(b':')) {
        while i < tokens.len() && !tokens[i].is(b'{') && !tokens[i].is(b';') {
            found.bases.extend(tokens[i].ident().map(str::to_string));
            i += 1;
        }
    }
    if !tokens.get(i).is_some_and(|t| t.is(b'{')) {
        return at + 1;
    }
    let end = matching(tokens, i);
    let (mut p, mut first) = (i + 1, i + 1);
    while p < end {
        match tokens[p].kind {
            // Le corps d'une méthode.
            Kind::Punct(b'{') => {
                p = matching(tokens, p) + 1;
                first = p;
            }
            Kind::Punct(b'(' | b'[') => p = matching(tokens, p) + 1,
            Kind::Punct(b';') => {
                let field = &tokens[first..p];
                // Une parenthèse : une méthode déclarée, ou un `register(...)`. Pas un champ.
                if !field.iter().any(|t| t.is(b'(')) {
                    let type_name = field.iter().filter_map(Token::ident).find(|word| !is_modifier(word));
                    let colon = field.iter().position(|t| t.is(b':'));
                    let semantic = colon.and_then(|c| field.get(c + 1)).and_then(Token::ident);
                    if let Some(type_name) = type_name {
                        found.fields.push((type_name.to_string(), semantic.map(str::to_string)));
                    }
                }
                p += 1;
                first = p;
            }
            _ => p += 1,
        }
    }
    if let Some(name) = name {
        structs.insert(name.to_string(), found);
    }
    end + 1
}

/// Lit une source prétraitée : ses fonctions, ses structures, et qui mentionne quoi.
pub fn scan(source: &str) -> Unit {
    let tokens = lex(source);
    let mut unit = Unit::default();
    // Pour chaque jeton : fait-il partie d'une définition de fonction ?
    let mut inside = vec![false; tokens.len()];
    // Les noms suivis d'une parenthèse qui déclarent une fonction sans l'appeler.
    let mut declared: HashSet<usize> = HashSet::new();
    let (mut i, mut start) = (0, 0);
    // Le premier jeton de l'en-tête `template<...>` de la déclaration en cours.
    let mut template: Option<usize> = None;

    while i < tokens.len() {
        let token = tokens[i];
        match token.kind {
            Kind::Punct(b';' | b'}') => {
                i += 1;
                start = i;
                template = None;
            }
            Kind::Punct(b'{') => {
                if tokens[start].ident() == Some("namespace") {
                    // Le contenu d'un espace de noms se lit comme le reste.
                    i += 1;
                    start = i;
                } else {
                    i = matching(&tokens, i) + 1;
                }
            }
            Kind::Punct(b'[') => i = matching(&tokens, i) + 1,
            Kind::Punct(b'(') => {
                let close = matching(&tokens, i);
                let next = |after: usize, punct: u8| tokens.get(after).is_some_and(|t| t.is(punct));
                match signature(&tokens, start, i, close) {
                    Some((mut function, after)) if next(after, b'{') => {
                        let end = matching(&tokens, after);
                        let first = template.unwrap_or(start);
                        function.template = template.is_some();
                        function.span = tokens[first].at..tokens[end].at + tokens[end].text.len();
                        for (at, inner) in tokens.iter().enumerate().take(end + 1).skip(first) {
                            inside[at] = true;
                            match inner.kind {
                                Kind::Ident => {
                                    function.mentions.insert(inner.text.to_string());
                                    if at > after && tokens.get(at + 1).is_some_and(|t| t.is(b'(')) {
                                        function.calls.insert(inner.text.to_string());
                                    }
                                }
                                // `patchconstantfunc("Nom")` désigne une fonction par son nom.
                                Kind::Text => {
                                    function.mentions.insert(inner.text.trim_matches('"').to_string());
                                }
                                _ => {}
                            }
                        }
                        unit.functions.push(function);
                        i = end + 1;
                        start = i;
                        template = None;
                    }
                    Some((_, after)) if next(after, b';') => {
                        declared.insert(i - 1);
                        i = close + 1;
                    }
                    _ => i = close + 1,
                }
            }
            Kind::Ident => match token.text {
                "struct" | "class" | "interface" => i = structure(&tokens, i, &mut unit.structs),
                "cbuffer" | "tbuffer" => {
                    let mut brace = i + 1;
                    while brace < tokens.len() && !tokens[brace].is(b'{') && !tokens[brace].is(b';') {
                        brace += 1;
                    }
                    i = if tokens.get(brace).is_some_and(|t| t.is(b'{')) { matching(&tokens, brace) + 1 } else { brace };
                    start = i;
                }
                "template" if i == start => {
                    template = Some(i);
                    i += 1;
                    if tokens.get(i).is_some_and(|t| t.is(b'<')) {
                        i = matching(&tokens, i) + 1;
                    }
                    start = i;
                }
                _ => i += 1,
            },
            _ => i += 1,
        }
    }

    for (at, token) in tokens.iter().enumerate() {
        if inside[at] || token.kind != Kind::Ident {
            continue;
        }
        unit.outside.insert(token.text.to_string());
        if !declared.contains(&at) && tokens.get(at + 1).is_some_and(|t| t.is(b'(')) {
            unit.outside_calls.insert(token.text.to_string());
        }
    }
    unit
}

impl Unit {
    /// Les sémantiques qu'un type porte : celles de ses champs, de ses bases et des structures qu'il contient.
    fn semantics(&self, type_name: &str, depth: usize, into: &mut Vec<String>) {
        let Some(found) = self.structs.get(type_name).filter(|_| depth < 8) else {
            return;
        };
        for base in &found.bases {
            self.semantics(base, depth + 1, into);
        }
        for (field_type, semantic) in &found.fields {
            match semantic {
                Some(semantic) => into.push(normalize(semantic)),
                None => self.semantics(field_type, depth + 1, into),
            }
        }
    }

    /// L'étape qu'une fonction tiendrait comme point d'entrée, `None` si elle n'en a pas l'air.
    /// `hint` : ce que le nom de la fonction ou du fichier laisse entendre.
    fn role(&self, function: &Function, hint: Option<Role>) -> Option<Role> {
        let attribute = |name: &str| function.attributes.iter().find(|a| a.name == name);
        if let Some(shader) = attribute("shader") {
            return Some(match shader.arguments.first().map(|kind| kind.to_ascii_lowercase()).as_deref() {
                Some("compute") => Role::Compute,
                Some("vertex") => Role::Vertex,
                Some("pixel") => Role::Pixel,
                Some("geometry") => Role::Unsupported("géométrie"),
                Some("hull" | "domain") => Role::Unsupported("tessellation"),
                Some("mesh") => Role::Mesh,
                Some("amplification") => Role::Amplification,
                Some("node") => Role::Unsupported("graphe de travail"),
                _ => Role::Unsupported("lancer de rayons"),
            });
        }
        // Avant `outputtopology` : un hull shader en porte un lui aussi.
        if ["patchconstantfunc", "outputcontrolpoints", "domain"].iter().any(|name| attribute(name).is_some()) {
            return Some(Role::Unsupported("tessellation"));
        }
        if attribute("outputtopology").is_some() {
            return Some(Role::Mesh);
        }
        if attribute("numthreads").is_some() {
            let dispatches = function.calls.contains("DispatchMesh");
            return Some(if dispatches { Role::Amplification } else { Role::Compute });
        }
        if attribute("maxvertexcount").is_some() {
            return Some(Role::Unsupported("géométrie"));
        }

        let (mut inputs, mut outputs) = (Vec::new(), Vec::new());
        outputs.extend(function.return_semantic.as_deref().map(normalize));
        self.semantics(&function.return_type, 0, &mut outputs);
        for param in &function.params {
            let mut carried: Vec<String> = param.semantic.as_deref().map(normalize).into_iter().collect();
            self.semantics(&param.type_name, 0, &mut carried);
            if param.output {
                outputs.extend(carried.iter().cloned());
            }
            if param.input {
                inputs.extend(carried);
            }
        }

        let pixel_only = |s: &String| s == "SV_TARGET" || s.starts_with("SV_DEPTH") || s == "SV_COVERAGE" || s == "SV_STENCILREF";
        if outputs.iter().any(pixel_only) {
            return Some(Role::Pixel);
        }
        if outputs.iter().any(|s| s == "SV_POSITION") {
            return Some(Role::Vertex);
        }
        // Reste ce que les sémantiques ne suffisent pas à dire.
        let writes_nothing = outputs.is_empty() && function.return_type == "void";
        match hint.filter(Role::guides) {
            // Un pixel shader qui n'écrit que la profondeur, ou rien du tout.
            Some(Role::Pixel) if writes_nothing && (!inputs.is_empty() || function.name == "main") => Some(Role::Pixel),
            None if writes_nothing && function.name == "main" && inputs.iter().any(|s| s == "SV_POSITION") => Some(Role::Pixel),
            // Un vertex shader qui alimente la tessellation ne sort pas de position.
            Some(Role::Vertex) if !outputs.is_empty() => Some(Role::Vertex),
            _ => None,
        }
    }

    /// Les points d'entrée du fichier : des fonctions que personne n'appelle et qui ont la forme
    /// d'un shader. `file_hint` : ce que le nom du fichier laisse entendre.
    ///
    /// Un fichier qui a un `main` n'a que lui : une autre fonction en forme de shader y est une
    /// fonction d'aide que ce fichier-ci n'appelle pas, venue d'un en-tête partagé.
    pub fn entries(&self, file_hint: Option<Role>) -> Vec<Entry> {
        let called: HashSet<&str> = self.functions.iter().flat_map(|f| f.calls.iter()).chain(self.outside_calls.iter()).map(String::as_str).collect();
        let mut entries: Vec<Entry> = Vec::new();
        for function in self.functions.iter().filter(|f| !f.template && !called.contains(f.name.as_str())) {
            let hint = marker(&function.name).map(|(role, _)| role).filter(Role::guides).or(file_hint);
            if let Some(role) = self.role(function, hint) {
                if !entries.iter().any(|e| e.name == function.name) {
                    entries.push(Entry { name: function.name.clone(), role });
                }
            }
        }
        if entries.iter().any(|e| e.name == "main") {
            entries.retain(|e| e.name == "main");
        }
        entries
    }

    /// La source sans les fonctions que `entry` n'atteint pas.
    ///
    /// Ce qui est hors des fonctions reste en place, donc tout ce que ce reste mentionne aussi.
    pub fn prune(&self, source: &str, entry: &str) -> String {
        let mut by_name: HashMap<&str, Vec<&Function>> = HashMap::new();
        for function in &self.functions {
            by_name.entry(function.name.as_str()).or_default().push(function);
        }
        let mut live: HashSet<&str> = HashSet::new();
        let mut queue: Vec<&str> = vec![entry];
        queue.extend(self.outside.iter().map(String::as_str).filter(|name| by_name.contains_key(name)));
        while let Some(name) = queue.pop() {
            if !live.insert(name) {
                continue;
            }
            for function in by_name.get(name).into_iter().flatten() {
                queue.extend(function.mentions.iter().map(String::as_str).filter(|m| by_name.contains_key(m) && !live.contains(m)));
            }
        }

        let mut kept = String::with_capacity(source.len());
        let mut from = 0;
        for function in self.functions.iter().filter(|f| !live.contains(f.name.as_str())) {
            kept.push_str(&source[from..function.span.start]);
            from = function.span.end;
        }
        kept.push_str(&source[from..]);
        kept
    }
}

/// Ce qu'un nom de fichier ou de fonction dit de l'étape, et où : `objectVS_simple`, `PSMain`,
/// `blur_ps`, `mesh.frag`, `MeshletMS`...
///
/// Les marques des étapes ordinaires passent d'abord. Celles d'un mesh shader et d'une étape
/// d'amplification, `MS` et `AS`, terminent aussi bien des sigles (`RMS`, `TLAS`) : elles ne
/// sont lues que dans un nom qui n'en porte pas d'autre.
pub fn marker(name: &str) -> Option<(Role, Range<usize>)> {
    let ordinary = |word: &str| match word {
        "vs" | "vert" | "vertex" => Some(Role::Vertex),
        "ps" | "frag" | "fragment" | "pixel" => Some(Role::Pixel),
        "cs" | "comp" | "compute" => Some(Role::Compute),
        _ => None,
    };
    let meshlet = |word: &str| match word {
        "ms" => Some(Role::Mesh),
        "as" => Some(Role::Amplification),
        _ => None,
    };
    marked(name, &ordinary).or_else(|| marked(name, &meshlet))
}

/// La dernière marque d'un nom. `role` : l'étape que désigne un mot en minuscules, deux lettres
/// pour un sigle collé à un autre mot.
fn marked(name: &str, role: &dyn Fn(&str) -> Option<Role>) -> Option<(Role, Range<usize>)> {
    // Un mot entier, entre tirets bas, points ou tirets.
    let mut end = name.len();
    for word in name.rsplit(['_', '.', '-']) {
        let start = end - word.len();
        if let Some(role) = role(&word.to_ascii_lowercase()) {
            return Some((role, start..end));
        }
        end = start.saturating_sub(1);
    }
    // Deux majuscules collées à un mot : la suite ne doit pas prolonger un sigle (`CSM`, `PSO`).
    let bytes = name.as_bytes();
    for at in (0..bytes.len().saturating_sub(1)).rev() {
        let pair = &bytes[at..at + 2];
        if !pair.iter().all(u8::is_ascii_uppercase) {
            continue;
        }
        let Some(role) = role(&String::from_utf8_lossy(pair).to_ascii_lowercase()) else {
            continue;
        };
        let ends_a_word = match (bytes.get(at + 2), bytes.get(at + 3)) {
            (None, _) => true,
            (Some(next), _) if next.is_ascii_lowercase() => false,
            (Some(next), then) if next.is_ascii_uppercase() => then.is_some_and(|c| c.is_ascii_lowercase()),
            _ => true,
        };
        if ends_a_word {
            return Some((role, at..at + 2));
        }
    }
    None
}

/// Le texte rendu par le préprocesseur, sans ses repères `#line` ni ses pages blanches.
pub fn tidy(text: &str) -> String {
    let mut tidy = String::with_capacity(text.len());
    let mut blank = true;
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim_start().starts_with("#line") {
            continue;
        }
        if line.is_empty() {
            if !blank {
                tidy.push('\n');
            }
            blank = true;
            continue;
        }
        blank = false;
        tidy.push_str(line);
        tidy.push('\n');
    }
    while tidy.ends_with("\n\n") {
        tidy.pop();
    }
    tidy
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(source: &str) -> Vec<(String, Role)> {
        scan(source).entries(None).into_iter().map(|e| (e.name, e.role)).collect()
    }

    fn entry(name: &str, role: Role) -> (String, Role) {
        (name.to_string(), role)
    }

    const PAIR: &str = "\
struct PSInput
{
    float4 position : SV_POSITION;
    float4 color : COLOR;
};

float4 Teinte(PSInput input)
{
    return input.color;
}

PSInput VSMain(float4 position : POSITION, float4 color : COLOR)
{
    PSInput result;
    result.position = position;
    result.color = color;
    return result;
}

float4 PSMain(PSInput input) : SV_TARGET
{
    return Teinte(input);
}
";

    #[test]
    fn comments_strings_and_directives_are_not_code() {
        let source = "#line 3 \"a{b.hlsl\"\n// void f() {}\n/* void g() {} */\nstatic const float x = 1.5e-3f; // fin\n#pragma once\n";
        let words: Vec<&str> = lex(source).iter().map(|t| t.text).collect();
        assert_eq!(words, ["static", "const", "float", "x", "=", "1.5e-3f", ";"]);
        let text: Vec<Kind> = lex("a::b : \"x\\\"y\" 0x1F-1").iter().map(|t| t.kind).collect();
        assert_eq!(text, [Kind::Ident, Kind::Scope, Kind::Ident, Kind::Punct(b':'), Kind::Text, Kind::Number, Kind::Punct(b'-'), Kind::Number]);
    }

    #[test]
    fn a_file_can_hold_a_vertex_and_a_pixel_entry() {
        assert_eq!(entries(PAIR), [entry("VSMain", Role::Vertex), entry("PSMain", Role::Pixel)]);
    }

    #[test]
    fn a_called_function_is_not_an_entry() {
        // Aide a la forme d'un vertex shader, mais elle est appelée.
        let source = "struct V { float4 p : SV_Position; };\nV Aide(V v) { return v; }\nV main(V v) { return Aide(v); }\n";
        assert_eq!(entries(source), [entry("main", Role::Vertex)]);
        // Une simple déclaration n'est pas un appel.
        let declared = "float4 main(float2 uv : TEXCOORD) : SV_Target;\nfloat4 main(float2 uv : TEXCOORD) : SV_Target { return 0; }\n";
        assert_eq!(entries(declared), [entry("main", Role::Pixel)]);
    }

    #[test]
    fn a_file_with_a_main_has_no_other_entry() {
        // Exporte vient d'un en-tête partagé : ce fichier-ci ne l'appelle pas, et ce n'est pas son shader.
        let source =
            "struct V { float4 p : SV_Position; };\nV Exporte(float3 p : POSITION) { V v; return v; }\nfloat4 main(V v) : SV_Target { return 0; }\n";
        assert_eq!(entries(source), [entry("main", Role::Pixel)]);
        assert_eq!(entries(&source.replace("main", "PSMain")), [entry("Exporte", Role::Vertex), entry("PSMain", Role::Pixel)]);
    }

    #[test]
    fn attributes_name_the_stage() {
        let source = "\
[numthreads(8, 8, 1)]
void Calcul(uint3 id : SV_DispatchThreadID) {}

[outputtopology(\"triangle\")]
[numthreads(1, 1, 1)]
void Maillage(uint id : SV_GroupThreadID) {}

[numthreads(1, 1, 1)]
void Tri() { Charge c; DispatchMesh(1, 1, 1, c); }

[shader(\"raygeneration\")]
void Rayons() {}

[shader(\"pixel\")]
float4 Explicite() : SV_Target { return 0; }

[maxvertexcount(3)]
void Geometrie(triangle Sommet entree[3], inout TriangleStream<Sommet> sortie) {}

[domain(\"tri\")]
[outputtopology(\"triangle_cw\")]
[patchconstantfunc(\"Constantes\")]
Sommet Coque(InputPatch<Sommet, 3> patch, uint i : SV_OutputControlPointID) { return patch[i]; }
";
        assert_eq!(
            entries(source),
            [
                entry("Calcul", Role::Compute),
                entry("Maillage", Role::Mesh),
                entry("Tri", Role::Amplification),
                entry("Rayons", Role::Unsupported("lancer de rayons")),
                entry("Explicite", Role::Pixel),
                entry("Geometrie", Role::Unsupported("géométrie")),
                entry("Coque", Role::Unsupported("tessellation")),
            ]
        );
    }

    #[test]
    fn semantics_are_found_through_structures_and_out_parameters() {
        let source = "\
struct Base { float4 position : SV_Position; };
struct Interne { float2 uv : TEXCOORD0; };
struct Sommet : Base { Interne interne; float3 Normale() { return 0; } };
struct Cibles { float4 a : SV_Target0; float4 b : SV_Target1; };

Sommet Sommets(float3 p : POSITION) { Sommet s; return s; }
Cibles Deux(Sommet s) { Cibles c; return c; }
void Sortie(Sommet s, out float4 couleur : SV_Target) { couleur = 0; }
void Profondeur(Sommet s, out float z : SV_DepthGreaterEqual) { z = 0; }
float3 Aide(Interne i) { return 0; }
";
        assert_eq!(
            entries(source),
            [entry("Sommets", Role::Vertex), entry("Deux", Role::Pixel), entry("Sortie", Role::Pixel), entry("Profondeur", Role::Pixel)]
        );
    }

    #[test]
    fn a_name_settles_what_semantics_leave_open() {
        // Un pixel shader qui n'écrit rien : seul son nom, ou celui du fichier, le distingue d'une fonction d'aide.
        let silent = "struct V { float4 p : SV_Position; float2 uv : TEXCOORD; };\nvoid Decoupe(V v) { clip(v.uv.x - 0.5); }\n";
        assert_eq!(scan(silent).entries(None), []);
        assert_eq!(scan(silent).entries(Some(Role::Pixel)), [Entry { name: "Decoupe".into(), role: Role::Pixel }]);
        assert_eq!(entries(&silent.replace("Decoupe", "DecoupePS")), [entry("DecoupePS", Role::Pixel)]);
        assert_eq!(entries(&silent.replace("Decoupe", "main")), [entry("main", Role::Pixel)]);

        // Un pixel shader sans entrée ni sortie existe aussi : il ne sert qu'à compléter un pipeline.
        let empty = "void main() {}\n";
        assert_eq!(scan(empty).entries(None), []);
        assert_eq!(scan(empty).entries(Some(Role::Pixel)), [Entry { name: "main".into(), role: Role::Pixel }]);

        // Un vertex shader qui ne sort pas de position : il alimente la tessellation.
        let patch = "struct P { float3 p : POSITION; };\nP main(float3 p : POSITION) { P o; o.p = p; return o; }\n";
        assert_eq!(scan(patch).entries(None), []);
        assert_eq!(scan(patch).entries(Some(Role::Vertex)), [Entry { name: "main".into(), role: Role::Vertex }]);
    }

    #[test]
    fn globals_buffers_and_templates_are_not_functions() {
        let source = "\
Texture2D<float4> Image : register(t0);
cbuffer Scene : register(b0) { float4x4 vue; float temps; }
static const float Noyau[3] = { 0.25, 0.5, 0.25 };
static const float Un = max(1.0, 0.5);
namespace outils { float Carre(float x) { return x * x; } }
template<typename T> T Double(T x) { return x + x; }

float4 main(float2 uv : TEXCOORD0) : SV_Target0
{
    return Image.Load(int3(0, 0, 0)) * outils::Carre(Double(Un)) * Noyau[1] * temps;
}
";
        let unit = scan(source);
        let names: Vec<&str> = unit.functions.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Carre", "Double", "main"]);
        assert!(unit.functions[1].template);
        assert_eq!(unit.entries(None), [Entry { name: "main".into(), role: Role::Pixel }]);
        assert!(unit.outside_calls.contains("max") && !unit.outside_calls.contains("Carre"));
    }

    #[test]
    fn stage_markers_are_read_in_file_and_function_names() {
        let role = |name: &str| marker(name).map(|(role, _)| role);
        for name in ["objectVS_simple", "VSMain", "PositionColorVS", "mesh_simple_vert", "quad.vs", "ImageVS2"] {
            assert_eq!(role(name), Some(Role::Vertex), "{name}");
        }
        for name in ["BlendUIHDRPS", "PSMain2", "objectPS_alphatest", "scene-pixel", "glow_frag", "PSSimpleBlurV"] {
            assert_eq!(role(name), Some(Role::Pixel), "{name}");
        }
        for name in ["BlurCS", "CSMain", "ffx_cs", "luminance.compute"] {
            assert_eq!(role(name), Some(Role::Compute), "{name}");
        }
        for name in ["main", "VShader", "CSMShadow", "LoadPSO", "ffx_fsr2_rcas_pass", "Tips", ""] {
            assert_eq!(role(name), None, "{name}");
        }
        assert_eq!(marker("objectVS_simple"), Some((Role::Vertex, 6..8)));
        assert_eq!(marker("blur_ps"), Some((Role::Pixel, 5..7)));

        // Un mesh shader et son étape d'amplification, quand rien d'autre ne marque le nom.
        assert_eq!(marker("MeshletMS"), Some((Role::Mesh, 7..9)));
        assert_eq!(marker("MeshletAS"), Some((Role::Amplification, 7..9)));
        assert_eq!(role("cull_as"), Some(Role::Amplification));
        assert_eq!(role("ResolveMSAA"), None);
        for name in ["BuildTLAS_CS", "AtlasPS", "PSSampleBIAS", "rms_vs"] {
            assert!(role(name).is_some_and(|role| role.guides()), "{name}");
        }
    }

    #[test]
    fn pruning_keeps_only_what_the_entry_reaches() {
        let source = "\
struct Lumiere { float3 couleur; float3 Eclaire() { return Attenue(couleur); } };
float3 Attenue(float3 c) { return c * 0.5; }
float Inutile(float x) { return x; }
float Aussi(float x) { return Inutile(x); }
float Gamma(float x) { return pow(x, 2.2); }
float3 Gamma(float3 x) { return pow(x, 2.2); }
template<typename T> T Jamais(T x) { return x; }
static const float Seuil = Initial(0.5);
float Initial(float x) { return x; }
float4 VSMain(float3 p : POSITION) : SV_Position { return float4(p, 1); }
float4 PSMain() : SV_Target { return Gamma(Seuil); }
";
        let unit = scan(source);
        let kept = unit.prune(source, "PSMain");
        for name in ["Attenue", "float Gamma", "float3 Gamma", "Initial", "PSMain", "struct Lumiere"] {
            assert!(kept.contains(name), "{name} devait rester :\n{kept}");
        }
        for name in ["Inutile", "Aussi", "Jamais", "template", "VSMain"] {
            assert!(!kept.contains(name), "{name} devait partir :\n{kept}");
        }
        assert_eq!(unit.prune(source, "VSMain").matches("Main").count(), 1);
    }

    #[test]
    fn preprocessor_output_is_tidied() {
        let raw = "#line 1 \"a.hlsl\"\n\n\n\nfloat x;   \n  #line 9 \"b.hlsli\"\n\n\n#pragma once\nfloat y;\n\n\n";
        assert_eq!(tidy(raw), "float x;\n\n#pragma once\nfloat y;\n");
    }

    #[test]
    fn unbalanced_text_does_not_panic() {
        for source in ["float4 main(", "struct S { float4 p : SV_Position;", "[numthreads(1", "void f() { (", "\"sans fin", "x = 1e", "é{"] {
            let unit = scan(source);
            let _ = unit.entries(None);
            let _ = unit.prune(source, "main");
        }
    }
}
