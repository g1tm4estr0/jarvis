<!-- docs/adr/0002-wiki-frontmatter.md -->
# ADR-0002: Канонический формат YAML-frontmatter для Markdown-проекции Wiki

- **Статус:** Принято (Этап 2A)
- **Дата:** 2026-10-24

## Контекст
В соответствии с п. 6 спецификации этапа 2 (`2.md`), редактируемая проекция страниц Wiki хранится в каталоге `data/wiki/` в формате Markdown, совместимом с Obsidian, и содержит frontmatter с полями:
- `page_id`
- `revision`
- `content_hash`
- `schema_version`

Obsidian ожидает блок YAML frontmatter между разделителями `---` в самом начале файла. При этом популярный крейт `serde_yaml` переведён в архив (`deprecated`), а структура метаданных страницы плоская и строго типизированная.

## Решение
1. Использовать канонический плоский YAML-frontmatter между строками `---` в начале Markdown-файла:
   ```yaml
   ---
   page_id: "019..."
   revision: 1
   content_hash: "a1b2..."
   schema_version: 1
   ---