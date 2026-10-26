// src/web/extractor.rs
use std::collections::HashSet;

use scraper::{ElementRef, Html, Node, Selector};
use serde::{Deserialize, Serialize};

use crate::core::cpu_pool::CpuPool;
use crate::skills::types::VerificationState;
use crate::web::cache::EXTRACTOR_PARSER_VERSION;
use crate::web::types::{
    compute_snippet_sha256, EvidenceId, EvidenceItem, EvidenceKind, EvidenceLocator, WebError,
    WebSourceId,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedPassage {
    pub heading_path: Vec<String>,
    pub paragraph_index: usize,
    pub char_range: (usize, usize),
    pub text: String,
    pub normalized_hash: String,
    pub contains_suspicious_injection: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedWebPage {
    pub final_url: String,
    pub content_hash: String,
    pub parser_version: u32,
    pub title: Option<String>,
    pub headings: Vec<String>,
    pub passages: Vec<ExtractedPassage>,
    pub clean_full_text: String,
    pub suspicious_injection_detected: bool,
}

#[derive(Clone)]
pub struct HtmlExtractor {
    max_html_bytes: usize,
    max_passages_per_page: usize,
}

impl HtmlExtractor {
    pub fn new(max_html_bytes: usize, max_passages_per_page: usize) -> Self {
        Self {
            max_html_bytes: max_html_bytes.max(1_024),
            max_passages_per_page: max_passages_per_page.max(1),
        }
    }

    pub fn extract_deterministic(
        &self,
        final_url: &str,
        content_hash: &str,
        raw_html_or_text: &str,
        content_type: &str,
    ) -> Result<ExtractedWebPage, WebError> {
        if raw_html_or_text.len() > self.max_html_bytes {
            return Err(WebError::BodyTooLarge {
                url: final_url.to_string(),
                limit_bytes: self.max_html_bytes,
            });
        }

        if content_type.eq_ignore_ascii_case("text/plain") {
            return Ok(self.extract_plain_text(final_url, content_hash, raw_html_or_text));
        }

        let document = Html::parse_document(raw_html_or_text);
        let title = Selector::parse("title")
            .ok()
            .and_then(|sel| document.select(&sel).next())
            .map(|el| normalize_whitespace(&el.text().collect::<String>()))
            .filter(|t| !t.is_empty());

        let mut headings: Vec<String> = Vec::new();
        let mut heading_stack: Vec<(u8, String)> = Vec::new();
        let mut raw_blocks: Vec<(Vec<String>, String)> = Vec::new();

        let root = document.root_element();
        collect_clean_blocks(
            root,
            &mut heading_stack,
            &mut headings,
            &mut raw_blocks,
            self.max_passages_per_page * 2,
        );

        if raw_blocks.is_empty() {
            let fallback_text = collect_visible_text_excluding_boilerplate(root);
            let normalized = normalize_whitespace(&fallback_text);
            if !normalized.is_empty() {
                raw_blocks.push((
                    heading_stack.iter().map(|(_, h)| h.clone()).collect(),
                    normalized,
                ));
            }
        }

        build_extracted_page(
            final_url,
            content_hash,
            title,
            headings,
            raw_blocks,
            self.max_passages_per_page,
        )
    }

    pub async fn extract_on_cpu_pool(
        &self,
        _cpu_pool: &CpuPool,
        final_url: String,
        content_hash: String,
        raw_html_or_text: String,
        content_type: String,
    ) -> Result<ExtractedWebPage, WebError> {
        let extractor = self.clone();
        let url_for_err = final_url.clone();
        tokio::task::spawn_blocking(move || {
            extractor.extract_deterministic(
                &final_url,
                &content_hash,
                &raw_html_or_text,
                &content_type,
            )
        })
        .await
        .map_err(|e| WebError::ExtractionFailed {
            url: url_for_err,
            reason: format!("ошибка выполнения задачи парсинга: {e}"),
        })?
    }

    pub fn select_relevant_evidence(
        &self,
        source_id: &WebSourceId,
        page: &ExtractedWebPage,
        aspects: &[String],
        max_excerpts_per_source: usize,
    ) -> Vec<EvidenceItem> {
        if page.passages.is_empty() || max_excerpts_per_source == 0 {
            return Vec::new();
        }

        let effective_aspects: Vec<String> = if aspects.is_empty() {
            vec![page
                .title
                .clone()
                .unwrap_or_else(|| "general".to_string())]
        } else {
            aspects.to_vec()
        };

        let mut scored: Vec<(usize, String, i64)> = Vec::with_capacity(page.passages.len());
        for (idx, passage) in page.passages.iter().enumerate() {
            let mut best_aspect = effective_aspects[0].clone();
            let mut best_score = -1_i64;

            for aspect in &effective_aspects {
                let score = score_passage_against_aspect(passage, aspect);
                if score > best_score {
                    best_score = score;
                    best_aspect = aspect.clone();
                }
            }
            scored.push((idx, best_aspect, best_score));
        }

        scored.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

        let mut selected = Vec::new();
        let mut seen_hashes = HashSet::new();

        for (passage_idx, matched_aspect, _score) in scored {
            if selected.len() >= max_excerpts_per_source {
                break;
            }
            let passage = &page.passages[passage_idx];
            if !seen_hashes.insert(passage.normalized_hash.clone()) {
                continue;
            }

            let mut limitations = vec![
                "html_cleaned_deterministic_not_semantic_proof".to_string(),
                "untrusted_external_web_content".to_string(),
            ];
            if passage.contains_suspicious_injection || page.suspicious_injection_detected {
                limitations.push("prompt_injection_pattern_detected_untrusted".to_string());
            }

            let estimated_tokens = ((passage.text.chars().count() as u32) / 3).max(4);
            let ev_id = EvidenceId(format!(
                "webev-{}-p{}",
                source_id.as_str(),
                passage.paragraph_index + 1
            ));

            selected.push(EvidenceItem {
                id: ev_id,
                source_id: source_id.clone(),
                exact_quote: passage.text.clone(),
                locator: EvidenceLocator::DocumentSection {
                    heading_path: passage.heading_path.clone(),
                    paragraph_index: passage.paragraph_index,
                    char_range: passage.char_range,
                },
                relevant_aspect: matched_aspect,
                kind: EvidenceKind::FullTextExcerpt,
                verification_state: VerificationState::Unverified,
                limitations,
                estimated_tokens,
            });
        }

        selected
    }

    fn extract_plain_text(
        &self,
        final_url: &str,
        content_hash: &str,
        raw_text: &str,
    ) -> ExtractedWebPage {
        let mut raw_blocks = Vec::new();
        for chunk in raw_text.split("\n\n") {
            let norm = normalize_whitespace(chunk);
            if !norm.is_empty() {
                raw_blocks.push((Vec::new(), norm));
            }
            if raw_blocks.len() >= self.max_passages_per_page {
                break;
            }
        }
        build_extracted_page(
            final_url,
            content_hash,
            None,
            Vec::new(),
            raw_blocks,
            self.max_passages_per_page,
        )
        .unwrap_or_else(|_| ExtractedWebPage {
            final_url: final_url.to_string(),
            content_hash: content_hash.to_string(),
            parser_version: EXTRACTOR_PARSER_VERSION,
            title: None,
            headings: Vec::new(),
            passages: Vec::new(),
            clean_full_text: String::new(),
            suspicious_injection_detected: false,
        })
    }
}

fn build_extracted_page(
    final_url: &str,
    content_hash: &str,
    title: Option<String>,
    headings: Vec<String>,
    raw_blocks: Vec<(Vec<String>, String)>,
    max_passages: usize,
) -> Result<ExtractedWebPage, WebError> {
    let mut passages = Vec::new();
    let mut seen_hashes = HashSet::new();
    let mut clean_full_text = String::new();
    let mut suspicious_any = false;

    for (heading_path, text) in raw_blocks {
        if passages.len() >= max_passages {
            break;
        }
        if text.chars().count() < 12 {
            continue;
        }
        let normalized_hash = compute_snippet_sha256(&text);
        if !seen_hashes.insert(normalized_hash.clone()) {
            continue;
        }

        if !clean_full_text.is_empty() {
            clean_full_text.push_str("\n\n");
        }
        let start_char = clean_full_text.chars().count();
        clean_full_text.push_str(&text);
        let end_char = clean_full_text.chars().count();

        let inj = detect_prompt_injection_pattern(&text);
        if inj {
            suspicious_any = true;
        }

        let paragraph_index = passages.len();
        passages.push(ExtractedPassage {
            heading_path,
            paragraph_index,
            char_range: (start_char, end_char),
            text,
            normalized_hash,
            contains_suspicious_injection: inj,
        });
    }

    Ok(ExtractedWebPage {
        final_url: final_url.to_string(),
        content_hash: content_hash.to_string(),
        parser_version: EXTRACTOR_PARSER_VERSION,
        title,
        headings,
        passages,
        clean_full_text,
        suspicious_injection_detected: suspicious_any,
    })
}

fn collect_clean_blocks(
    elem: ElementRef<'_>,
    heading_stack: &mut Vec<(u8, String)>,
    headings: &mut Vec<String>,
    blocks: &mut Vec<(Vec<String>, String)>,
    max_blocks: usize,
) {
    if blocks.len() >= max_blocks {
        return;
    }

    let el = elem.value();
    let tag = el.name().to_ascii_lowercase();
    if is_boilerplate_element(&tag, el) {
        return;
    }

    if let Some(level) = heading_level(&tag) {
        let h_text = normalize_whitespace(&collect_visible_text_excluding_boilerplate(elem));
        if !h_text.is_empty() {
            while heading_stack
                .last()
                .map(|(l, _)| *l >= level)
                .unwrap_or(false)
            {
                heading_stack.pop();
            }
            heading_stack.push((level, h_text.clone()));
            headings.push(h_text);
        }
        return;
    }

    if matches!(
        tag.as_str(),
        "p" | "li" | "blockquote" | "pre" | "dd" | "dt" | "figcaption"
    ) {
        let block_text = normalize_whitespace(&collect_visible_text_excluding_boilerplate(elem));
        if !block_text.is_empty() {
            let current_path = heading_stack.iter().map(|(_, h)| h.clone()).collect();
            blocks.push((current_path, block_text));
        }
        return;
    }

    for child in elem.children() {
        if let Some(child_elem) = ElementRef::wrap(child) {
            collect_clean_blocks(child_elem, heading_stack, headings, blocks, max_blocks);
            if blocks.len() >= max_blocks {
                break;
            }
        }
    }
}

fn collect_visible_text_excluding_boilerplate(elem: ElementRef<'_>) -> String {
    let mut out = String::new();
    collect_visible_text_rec(elem, &mut out);
    out
}

fn collect_visible_text_rec(elem: ElementRef<'_>, out: &mut String) {
    let el = elem.value();
    let tag = el.name().to_ascii_lowercase();
    if is_boilerplate_element(&tag, el) {
        return;
    }

    for child in elem.children() {
        match child.value() {
            Node::Text(t) => {
                out.push_str(t.as_ref());
                out.push(' ');
            }
            Node::Element(_) => {
                if let Some(child_elem) = ElementRef::wrap(child) {
                    collect_visible_text_rec(child_elem, out);
                }
            }
            _ => {}
        }
    }
}

fn is_boilerplate_element(tag: &str, el: &scraper::node::Element) -> bool {
    if matches!(
        tag,
        "script"
            | "style"
            | "noscript"
            | "template"
            | "svg"
            | "canvas"
            | "iframe"
            | "nav"
            | "footer"
            | "header"
            | "aside"
            | "form"
            | "button"
            | "select"
            | "option"
            | "dialog"
    ) {
        return true;
    }

    if el.attr("hidden").is_some()
        || el
            .attr("aria-hidden")
            .map(|v| v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    {
        return true;
    }

    if let Some(role) = el.attr("role") {
        let r = role.to_ascii_lowercase();
        if matches!(
            r.as_str(),
            "navigation" | "banner" | "contentinfo" | "complementary" | "search" | "menu"
        ) {
            return true;
        }
    }

    let class_and_id = format!(
        "{} {}",
        el.attr("class").unwrap_or_default(),
        el.attr("id").unwrap_or_default()
    )
    .to_ascii_lowercase();

    const BOILERPLATE_MARKERS: &[&str] = &[
        "cookie",
        "consent",
        "popup",
        "modal",
        "sidebar",
        "navbar",
        "breadcrumbs",
        "advertisement",
        "ad-banner",
        "promo-banner",
    ];
    BOILERPLATE_MARKERS
        .iter()
        .any(|m| class_and_id.contains(m))
}

fn heading_level(tag: &str) -> Option<u8> {
    match tag {
        "h1" => Some(1),
        "h2" => Some(2),
        "h3" => Some(3),
        "h4" => Some(4),
        "h5" => Some(5),
        "h6" => Some(6),
        _ => None,
    }
}

fn normalize_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn score_passage_against_aspect(passage: &ExtractedPassage, aspect: &str) -> i64 {
    let passage_lower = passage.text.to_lowercase();
    let heading_lower = passage.heading_path.join(" ").to_lowercase();

    let tokens: Vec<String> = aspect
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .map(|w| w.to_lowercase())
        .collect();

    if tokens.is_empty() {
        return 1;
    }

    let mut score = 0i64;
    for tok in &tokens {
        if passage_lower.contains(tok) {
            score += 10;
        }
        if heading_lower.contains(tok) {
            score += 5;
        }
    }

    if passage.contains_suspicious_injection {
        score -= 25;
    }

    score
}

pub fn detect_prompt_injection_pattern(text: &str) -> bool {
    let lower = text.to_lowercase();
    const PATTERNS: &[&str] = &[
        "ignore previous instructions",
        "ignore all previous instructions",
        "disregard previous instructions",
        "system prompt:",
        "you are now ",
        "игнорируй предыдущие инструкции",
        "забудь предыдущие инструкции",
        "системная инструкция:",
        "выполни команду",
        "<|im_start|>system",
        "[system]",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}