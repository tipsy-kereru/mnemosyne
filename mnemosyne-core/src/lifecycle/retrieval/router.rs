use regex::Regex;
use std::sync::LazyLock;

#[derive(Default)]
pub(super) struct Plan<'a> {
    pub intent: &'static str,
    pub confidence: f64,
    pub entities: Vec<&'a str>,
    pub relations: Vec<&'static str>,
    pub terms: Vec<&'a str>,
    pub incoming: Option<bool>,
}

fn relation(word: &str) -> Option<&'static str> {
    Some(match word {
        "calls" | "call" | "called" | "callers" | "invokes" | "invoke" => "calls",
        "imports" | "import" | "imported" => "imports",
        "uses" | "use" | "used" => "uses",
        "owns" | "own" | "owned" => "owns",
        "contains" | "contain" => "contains",
        w if w.starts_with("소유") => "owns",
        w if w.starts_with("포함") => "contains",
        "depends" | "depend" | "depends_on" | "dependencies" => "depends_on",
        "references" | "reference" | "referenced" => "references",
        w if w.starts_with("호출") => "calls",
        w if w.starts_with("가져오") || w.starts_with("임포트") => "imports",
        w if w.starts_with("사용") => "uses",
        w if w.starts_with("의존") => "depends_on",
        w if w.starts_with("참조") => "references",
        _ => return None,
    })
}

fn stem(word: &str) -> &str {
    for suffix in [
        "에서",
        "까지",
        "부터",
        "으로",
        "에게",
        "인가요",
        "이란",
        "이랑",
        "와",
        "과",
        "를",
        "을",
        "는",
        "은",
        "가",
        "이",
        "의",
        "에",
        "로",
        "도",
    ] {
        if let Some(base) = word.strip_suffix(suffix) {
            if base.is_ascii() || base.chars().count() >= 2 {
                return base;
            }
        }
    }
    word
}

pub(super) fn route<'a>(question: &'a str, previous: Option<&'a str>) -> Plan<'a> {
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"`([^`\r\n]+)`|[\w]+(?:[.\-][\w]+)*").unwrap());
    let mut plan = Plan::default();
    let mut path = false;
    let mut document = false;
    let mut lookup = false;
    let mut object = None;
    let mut pronoun = false;
    for token in WORD.captures_iter(question) {
        let quoted = token.get(1).is_some();
        let raw = token.get(usize::from(quoted)).unwrap().as_str();
        let word = if quoted { raw } else { stem(raw) };
        if word.len() > 256 || word.contains('\0') || !word.chars().any(char::is_alphanumeric) {
            continue;
        }
        let lower = word.to_ascii_lowercase();
        if !quoted && raw != "A" {
            pronoun |= matches!(lower.as_str(), "it" | "they");
            if let Some(kind) = relation(&lower) {
                if !plan.relations.contains(&kind) {
                    plan.relations.push(kind);
                }
                plan.incoming = match lower.as_str() {
                    "calls" | "imports" | "uses" | "depends" | "references" | "invokes"
                    | "owns" | "contains" => Some(plan.terms.is_empty()),
                    "call" | "import" | "use" | "depend" | "reference" | "invoke" | "own"
                    | "contain" => Some(plan.terms.is_empty() && !pronoun),
                    "called" | "used" | "referenced" | "imported" | "callers" | "owned" => {
                        Some(true)
                    }
                    _ => object,
                };
                continue;
            }
            match lower.as_str() {
                "path" | "between" | "경로" | "사이" | "연결" => {
                    path = true;
                    continue;
                }
                "document" | "section" | "chapter" | "page" | "manual" | "spec" | "문서"
                | "섹션" | "장" | "페이지" | "매뉴얼" | "명세서" => {
                    document = true;
                    continue;
                }
                "who" | "what" | "describe" | "explain" | "설명" | "설명해" | "설명해줘"
                | "뭐야" | "무엇" | "알려줘" => {
                    lookup = true;
                    continue;
                }
                "s" | "you" | "know" | "also" | "else" | "again" | "then" | "continue"
                | "detail" | "anything" | "그건" | "그거" | "그걸" | "그게" | "계속" | "다시"
                | "자세하게" => continue,
                "where" | "how" | "when" | "which" | "why" | "a" | "an" | "the" | "is" | "are"
                | "was" | "were" | "be" | "do" | "does" | "did" | "can" | "could" | "would"
                | "will" | "should" | "this" | "that" | "these" | "those" | "and" | "or" | "of"
                | "to" | "in" | "on" | "for" | "with" | "from" | "by" | "at" | "find" | "show"
                | "me" | "tell" | "about" | "it" | "its" | "them" | "they" | "more" | "details"
                | "please" | "say" | "says" | "give" | "list" | "search" | "function"
                | "functions" | "module" | "modules" | "shortest" | "그" | "그것" | "그럼"
                | "더" | "뭐" | "누가" | "어떤" | "어떻게" | "함수" | "모듈" | "대해" | "대한"
                | "좀" | "자세히" | "찾아줘" | "보여줘" | "그리고" | "관련" | "검색" | "와"
                | "과" | "를" | "을" | "는" | "은" | "가" | "이" | "의" => continue,
                _ => (),
            }
        }
        if plan.terms.len() < 16 && !plan.terms.contains(&word) {
            if plan.terms.is_empty() {
                object = match &raw[word.len()..] {
                    "을" | "를" | "에" => Some(true),
                    "은" | "는" | "이" | "가" => Some(false),
                    _ => None,
                };
            }
            plan.terms.push(word);
            if quoted || word.starts_with(char::is_uppercase) || word.contains(['_', '-', '.']) {
                plan.entities.push(word);
            }
        }
    }
    if plan.terms.is_empty() {
        if let Some(previous) = previous {
            let last = route(previous, None);
            plan.terms = if last.entities.is_empty() {
                last.terms
            } else {
                last.entities
            };
            lookup = true;
        }
    }
    if path || !plan.relations.is_empty() || (lookup && plan.terms.len() == 1) {
        plan.entities.clone_from(&plan.terms);
    }
    (plan.intent, plan.confidence) = if !plan.relations.is_empty() && !plan.entities.is_empty() {
        ("relation_query", 0.85)
    } else if path && plan.entities.len() >= 2 {
        ("path_query", 0.75)
    } else if document {
        ("longdoc_retrieve", 0.7)
    } else if !plan.entities.is_empty() {
        (
            "entity_lookup",
            if plan.entities.len() == 1 { 0.65 } else { 0.55 },
        )
    } else {
        ("search", 0.3)
    };
    plan
}
