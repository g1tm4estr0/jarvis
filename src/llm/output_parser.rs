// src/llm/output_parser.rs
use crate::error::LlmError;
use crate::llm::protocol::LlmEvent;

const OPEN_TAG: &str = "<think>";
const CLOSE_TAG: &str = "</think>";

#[derive(Debug, Default, Clone)]
pub struct StatefulOutputParser {
    in_think_block: bool,
    saw_structured_reasoning: bool,
    pending_buf: String,
    started_content: bool,
}

impl StatefulOutputParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Создаёт парсер в состоянии открытого `<think>`, если шаблон сервера
    /// открывает `<think>` в промпте и присылает только закрывающий `</think>`.
    pub fn with_open_think_block(open: bool) -> Self {
        Self {
            in_think_block: open,
            saw_structured_reasoning: false,
            pending_buf: String::new(),
            started_content: false,
        }
    }

    pub fn is_in_think_block(&self) -> bool {
        self.in_think_block
    }

    /// Обрабатывает очередную дельту из SSE-события.
    /// Предпочитает структурированное поле `reasoning_content`, а для `content`
    /// удерживает неполные теги `<think>` / `</think>` на границах чанков.
    pub fn push_structured(
        &mut self,
        content: Option<&str>,
        reasoning_content: Option<&str>,
    ) -> Vec<LlmEvent> {
        let mut events = Vec::new();

        if let Some(rc) = reasoning_content {
            if !rc.is_empty() {
                self.saw_structured_reasoning = true;
                events.push(LlmEvent::ReasoningDelta(rc.to_string()));
            }
        }

        if let Some(c) = content {
            if !c.is_empty() {
                if self.saw_structured_reasoning && !self.in_think_block && self.pending_buf.is_empty()
                {
                    events.push(LlmEvent::ContentDelta(c.to_string()));
                } else {
                    self.push_tagged_content(c, &mut events);
                }
            }
        }

        events
    }

    fn push_tagged_content(&mut self, chunk: &str, out: &mut Vec<LlmEvent>) {
        self.pending_buf.push_str(chunk);

        loop {
            if self.pending_buf.is_empty() {
                break;
            }

            if !self.in_think_block {
                // Ищем открывающий `<think>`
                if let Some(pos) = self.pending_buf.find(OPEN_TAG) {
                    let before = &self.pending_buf[..pos];
                    if !before.is_empty() {
                        self.started_content = true;
                        out.push(LlmEvent::ContentDelta(before.to_string()));
                    }
                    let after_idx = pos + OPEN_TAG.len();
                    self.pending_buf.drain(..after_idx);
                    self.in_think_block = true;
                    continue;
                }

                // Проверяем, не оканчивается ли буфер на префикс `<think>`
                let hold = longest_tag_prefix_suffix(&self.pending_buf, OPEN_TAG);
                let emit_len = self.pending_buf.len() - hold;
                if emit_len > 0 {
                    let text = self.pending_buf[..emit_len].to_string();
                    self.pending_buf.drain(..emit_len);
                    self.started_content = true;
                    out.push(LlmEvent::ContentDelta(text));
                }
                break;
            } else {
                // Внутри `<think> ... </think>` ищем закрывающий `</think>`
                if let Some(pos) = self.pending_buf.find(CLOSE_TAG) {
                    let reasoning_part = &self.pending_buf[..pos];
                    if !reasoning_part.is_empty() {
                        out.push(LlmEvent::ReasoningDelta(reasoning_part.to_string()));
                    }
                    let after_idx = pos + CLOSE_TAG.len();
                    self.pending_buf.drain(..after_idx);
                    self.in_think_block = false;
                    // Срезаем ведущий перевод строки сразу после `</think>`, если он есть
                    if self.pending_buf.starts_with("\r\n") {
                        self.pending_buf.drain(..2);
                    } else if self.pending_buf.starts_with('\n') {
                        self.pending_buf.drain(..1);
                    }
                    continue;
                }

                // Удерживаем возможный префикс `</think>` на конце чанка
                let hold = longest_tag_prefix_suffix(&self.pending_buf, CLOSE_TAG);
                let emit_len = self.pending_buf.len() - hold;
                if emit_len > 0 {
                    let reasoning_part = self.pending_buf[..emit_len].to_string();
                    self.pending_buf.drain(..emit_len);
                    out.push(LlmEvent::ReasoningDelta(reasoning_part));
                }
                break;
            }
        }
    }

    /// Вызывается при получении финального маркера потока (`[DONE]` или `finish_reason`).
    /// Если reasoning-блок остался незакрытым, возвращает ошибку протокола и НЕ выпускает
    /// остаток буфера в `ContentDelta`.
    pub fn finish(&mut self) -> Result<Vec<LlmEvent>, LlmError> {
        let mut events = Vec::new();

        if self.in_think_block {
            if !self.pending_buf.is_empty() {
                let tail = std::mem::take(&mut self.pending_buf);
                events.push(LlmEvent::ReasoningDelta(tail));
            }
            return Err(LlmError::Protocol(
                "unterminated <think> reasoning block at end of stream".to_string(),
            ));
        }

        if !self.pending_buf.is_empty() {
            let tail = std::mem::take(&mut self.pending_buf);
            events.push(LlmEvent::ContentDelta(tail));
        }

        Ok(events)
    }
}

/// Возвращает длину самого длинного суффикса `buf`, который является собственным
/// непустым префиксом `tag`.
fn longest_tag_prefix_suffix(buf: &str, tag: &str) -> usize {
    let max_check = buf.len().min(tag.len().saturating_sub(1));
    for len in (1..=max_check).rev() {
        let start = buf.len() - len;
        if buf.is_char_boundary(start) && &buf[start..] == &tag[..len] {
            return len;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_structured_reasoning_field() {
        let mut parser = StatefulOutputParser::new();
        let ev1 = parser.push_structured(None, Some("Сначала подумаем..."));
        let ev2 = parser.push_structured(Some("Готовый ответ."), None);
        let tail = parser.finish().expect("clean finish");

        assert_eq!(
            ev1,
            vec![LlmEvent::ReasoningDelta("Сначала подумаем...".to_string())]
        );
        assert_eq!(
            ev2,
            vec![LlmEvent::ContentDelta("Готовый ответ.".to_string())]
        );
        assert!(tail.is_empty());
    }

    #[test]
    fn parses_split_think_tags_across_arbitrary_chunks() {
        let mut parser = StatefulOutputParser::new();
        let chunks = [
            "<th",
            "ink>Рассуж",
            "дение</t",
            "hink>\nФинальный ",
            "ответ!",
        ];

        let mut all = Vec::new();
        for ch in chunks {
            all.extend(parser.push_structured(Some(ch), None));
        }
        all.extend(parser.finish().expect("must finish cleanly"));

        let mut reasoning = String::new();
        let mut content = String::new();
        for ev in all {
            match ev {
                LlmEvent::ReasoningDelta(s) => reasoning.push_str(&s),
                LlmEvent::ContentDelta(s) => content.push_str(&s),
                other => panic!("unexpected event: {other:?}"),
            }
        }

        assert_eq!(reasoning, "Рассуждение");
        assert_eq!(content, "Финальный ответ!");
    }

    #[test]
    fn missing_closing_think_delimiter_never_leaks_to_content() {
        let mut parser = StatefulOutputParser::new();
        let mut emitted = Vec::new();
        emitted.extend(parser.push_structured(Some("<think>Секретная мысль без закрытия"), None));
        emitted.extend(parser.push_structured(Some(" и продолжение</th"), None));

        for ev in &emitted {
            assert!(
                !matches!(ev, LlmEvent::ContentDelta(_)),
                "unterminated think block must never emit ContentDelta"
            );
        }

        let res = parser.finish();
        assert!(matches!(res, Err(LlmError::Protocol(_))));
    }

    #[test]
    fn partial_angle_bracket_in_normal_text_is_flushed_on_finish() {
        let mut parser = StatefulOutputParser::new();
        let mut ev = parser.push_structured(Some("2 < 3 и <th"), None);
        ev.extend(parser.finish().expect("valid finish"));

        let combined: String = ev
            .into_iter()
            .map(|e| match e {
                LlmEvent::ContentDelta(s) => s,
                other => panic!("unexpected: {other:?}"),
            })
            .collect();
        assert_eq!(combined, "2 < 3 и <th");
    }
}