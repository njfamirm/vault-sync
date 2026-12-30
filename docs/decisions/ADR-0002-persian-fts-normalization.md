# ADR-0002: Persian FTS5 normalization and forward-only reindex

- Status: accepted
- Date: 2026-12-30

## Context

`notes_fts` used SQLite FTS5 `unicode61 remove_diacritics 2` over raw Markdown. That tokenizer does not unify Persian/Arabic letter variants or ZWNJ: a note containing `كتاب` (Arabic kaf) was not found by `کتاب` (Persian keheh), `علي` (Arabic yeh) missed `علی`, and `می‌رود` (with ZWNJ) did not match `میرود` or the spaced `می رود`. Existing databases already contain a raw FTS index, so a query-side-only change would silently miss old rows until they are rewritten.

## Decision

1. Add `core::text::normalize_persian` and apply the same function to indexed text and to queries:
   - NFC first; fold `ي`/`ى` -> `ی`, `ك` -> `ک`, `ة`/`ۀ` -> `ه`, `آ`/`أ`/`إ`/`ٱ` -> `ا`.
   - Remove harakat/diacritics, tatweel, ZWNJ/ZWJ and other zero-width format controls (ZWNJ joins the word: `می‌رود` -> `میرود`).
   - Map Persian and Arabic-Indic digits to ASCII; collapse whitespace and trim.
2. Index each live `.md` file's normalized title and body into `notes_fts` (table columns unchanged). Search titles and snippets are therefore returned in normalized form.
3. Build queries from normalized terms only, always quoted (no FTS operator injection):
   - Bare terms are prefix terms (`"term"*`). For runs of 2-5terms the query ORs every adjacent-merged spelling (`"می"* "رود"*` OR `"میرود"*`), so `می رود` also matches `میرود`/`می‌رود`; longer runs use the plain AND form plus one fully joined alternative.
   - Double-quoted `"..."` segments are exact ordered phrases (normalized per word).
   - This is deterministic string normalization, not stemming or fuzzy matching. A note that writes a compound only with a space (`می رود`) yields two tokens and is not matched by a single joined query (`میرود`); it matches the spaced query or an exact phrase. Documented in README and locked by tests.
4. Rejected alternative: indexing both joined and spaced copies of each note. It doubles the index, can create false phrase matches across copy boundaries, and still needs a query-side rule; the single normalized index plus query merging is simpler.
5. Migration is forward-only via SQLite `PRAGMA user_version`. Version 1 was implicit (never set); version 2 is the normalized index. `Database::open` runs schema creation, and when `user_version < 2` it rebuilds `notes_fts` from live `.md` rows + blobs inside one `BEGIN IMMEDIATE` transaction together with the version bump. Missing or non-UTF-8 blobs are skipped without blocking startup; file/history/blob tables are not modified. Reopening at version 2 does nothing.

## Consequences

- Old raw indexes are repaired automatically on the first open after upgrade; a crash during the rebuild rolls back and reruns.
- Upgrade cost is one linear pass over live `.md` blobs; acceptable for single-node MVP vaults.
- Search snippets/titles are normalized; no morphological stemming, and joined queries cannot split a spaced-only compound.
- Tests: normalization unit tests, query-builder unit tests, API tests for `كتاب`/`کتاب`, `ي`/`ی`, `می‌رود`/`میرود`/`می رود`, tatweel/diacritics, digits, title/body/phrase search, and a legacy raw-index DB migration test.
