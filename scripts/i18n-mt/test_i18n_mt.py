"""离线单测（假翻译器，不调接口）：python3 -m unittest discover -s scripts/i18n-mt -p 'test_*.py'"""

from __future__ import annotations

import email.utils
import json
import tempfile
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest import mock

import docs
from catalogs import Surface, TsCatalog, merge_order, sync_surface
from common import (
    BUDGET,
    FatalApiError,
    LocaleConfig,
    MemoryPool,
    RateLimitError,
    Report,
    SourceLock,
    check_translation,
    configure_batching,
    numbered_mask,
    plan_catalog,
    short_hash,
    site_locale_config,
    translate_catalog,
)
from docs import DOCS, DocDraft, DocPlan, align_blocks, heading_slugs, map_anchors, render_doc
from qwen import FATAL_ERROR_CODES, error_codes, retry_after_seconds


def fake_translate(text, source_lang, target_lang, terms, tm, domains):
    return "译" + text


def config(**overrides):
    values = dict(
        locale="zh", target_lang="Chinese", source="en", domains="", keep=["FluxDown"], terms={}, copy_keys=["searchKeywords*"]
    )
    values.update(overrides)
    return LocaleConfig(**values)


class CatalogPlanTest(unittest.TestCase):
    def test_classifies_keys(self):
        source = {
            "languageNativeName": "English",
            "fresh": "Hello",
            "stale": "Changed text",
            "manual": "Manual",
            "missing": "Missing {name}",
            "searchKeywordsA": "a b",
            "symbols": "{n}%",
            "placeholderCopy": "Copied for tsc",
        }
        target = {
            "languageNativeName": "Español",
            "fresh": "Hola",
            "stale": "Viejo",
            "manual": "Manual es",
            "placeholderCopy": "Copied for tsc",
            "gone": "x",
        }
        lock = {"fresh": short_hash("Hello"), "stale": short_hash("Old text")}
        cfg = config()
        plan = plan_catalog(source, target, lock, cfg.is_copy_key, ("languageNativeName",), None, (source,))
        self.assertEqual(plan.pending, ["stale", "missing", "placeholderCopy"])
        self.assertEqual(plan.adopted, ["languageNativeName", "manual"])
        self.assertEqual(plan.copies, {"searchKeywordsA": "a b", "symbols": "{n}%"})
        self.assertEqual(plan.orphans, ["gone"])

    def test_limit_defers_rest(self):
        source = {f"k{i}": f"text {i}" for i in range(5)}
        plan = plan_catalog(source, {}, {}, lambda key: False, (), 2)
        self.assertEqual((plan.pending, plan.deferred), (["k0", "k1"], 3))

    def test_merge_order_keeps_target_order_and_inserts_after_source_neighbour(self):
        order = merge_order(["b", "a", "old"], ["c", "z"], {"old"}, ["z", "a", "b", "c"])
        self.assertEqual(order, ["z", "b", "c", "a"])


class CheckTest(unittest.TestCase):
    def test_placeholders_newlines_and_big5(self):
        self.assertIsNone(check_translation("Hi {name}", "嗨 {name}", True))
        self.assertIn("占位符", check_translation("Hi {name}", "嗨 {nombre}", False))
        self.assertIn("换行", check_translation("a\nb", "ab", False))
        self.assertIn("Big5", check_translation("Files", "文件设置", True))
        self.assertIn("HTML", check_translation('Read <a href="/x">docs</a>', "Lee docs", False))

    def test_numbered_mask_roundtrip(self):
        masked, restore = numbered_mask("{count} of {total} from {count}")
        self.assertEqual(masked, "{1} of {2} from {1}")
        self.assertEqual(restore("{2} 中的 {1}"), "{total} 中的 {count}")

    def test_memory_prefers_overlap(self):
        pool = MemoryPool([("Pause all downloads", "全部暂停"), ("Open settings", "打开设置")])
        self.assertEqual(pool.select("Pause selected downloads")[0]["target"], "全部暂停")

    def test_terms_match_whole_words_only(self):
        cfg = config(terms={"Task": "任务"})
        self.assertEqual(cfg.terms_for("New task"), [{"source": "Task", "target": "任务"}])
        self.assertEqual(cfg.terms_for("Multitasking"), [])

    def test_terms_follow_source_case(self):
        cfg = config(locale="es", target_lang="Spanish", terms={"Task": "Tarea", "Task group": "Grupo de tareas"})
        self.assertEqual(
            cfg.terms_for("Move the task to a task group"),
            [{"source": "task", "target": "tarea"}, {"source": "task group", "target": "grupo de tareas"}],
        )
        self.assertEqual(cfg.terms_for("Task list")[0], {"source": "Task", "target": "Tarea"})
        tr = config(locale="tr", target_lang="Turkish", terms={"Cancel": "İptal"})
        self.assertEqual(tr.terms_for("or cancel"), [{"source": "cancel", "target": "iptal"}])

    def test_site_config_reads_from_english(self):
        tw = site_locale_config("zh-tw")
        self.assertEqual((tw.source, tw.target_lang), ("en", "Traditional Chinese"))
        self.assertTrue(tw.domains.startswith("Website and documentation"))
        self.assertEqual(tw.terms["Settings"], "設定")
        self.assertFalse(any("\u4e00" <= ch <= "\u9fff" for term in tw.terms for ch in term))


TS = """/**
 * Russian
 */
import type { MessageKey } from "./zh-CN";

const ru: Record<MessageKey, string> = {
  // Header
  "a": "A",
  "long":
    "A long value that was wrapped by prettier because it does not fit in eighty columns",

  "c": "C",
};

export default ru;
"""


class BatchTest(unittest.TestCase):
    def tearDown(self):
        configure_batching(1, 1200)

    def test_batches_single_lines_and_falls_back_per_item(self):
        configure_batching(10, 1200)
        calls = []

        def translate(text, source_lang, target_lang, terms, tm, domains):
            calls.append(text)
            lines = text.split("\n")
            if len(lines) > 1:
                # 模型把第二行的占位符译坏：该条单独重试，其余照用批量结果。
                return "\n".join("译" + (line.replace("{name}", "{nombre}") if i == 1 else line) for i, line in enumerate(lines))
            return "译" + text

        source = {"a": ("Open", "English"), "b": ("Hi {name}", "English"), "c": ("Close", "English"), "d": ("Two\nlines", "English")}
        done, failures = translate_catalog(translate, config(), list(source), source, MemoryPool([]), 2)
        self.assertEqual(failures, {})
        self.assertEqual(done, {"a": "译Open", "b": "译Hi {name}", "c": "译Close", "d": "译Two\n译lines"})
        self.assertIn("Open\nHi {name}\nClose", calls)
        self.assertIn("Hi {name}", calls)
        self.assertEqual(len(calls), 3)

    def test_rate_limit_exhaustion_does_not_retry_per_item(self):
        configure_batching(10, 1200)
        calls = []

        def translate(text, source_lang, target_lang, terms, tm, domains):
            calls.append(text)
            raise RateLimitError("限流重试 12 次仍失败：HTTP 429")

        source = {"a": ("Open", "English"), "b": ("Close", "English")}
        done, failures = translate_catalog(translate, config(), list(source), source, MemoryPool([]), 2)
        self.assertEqual(done, {})
        self.assertEqual(set(failures), {"a", "b"})
        self.assertEqual(calls, ["Open\nClose"])


class ResumeTest(unittest.TestCase):
    """中途停止的一轮必须留下已译部分，下一轮只补剩余条目。"""

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.lock_path = Path(self.dir.name) / "lock.json"
        self.store = {"de": {}, "ja": {}}
        self.calls = []
        BUDGET.start(0)

    def tearDown(self):
        BUDGET.start(0)
        self.dir.cleanup()

    def surface(self):
        def write(locale, values, order):
            self.store[locale] = {key: values[key] for key in order}

        return Surface(
            name="t",
            lock=SourceLock(self.lock_path, "src"),
            source={f"k{i}": f"text {i}" for i in range(3)},
            zh_source={},
            locales=["de", "ja"],
            read=lambda locale: dict(self.store[locale]),
            write=write,
            protected=(),
            use_copy_keys=False,
            config_for=lambda locale: config(locale=locale),
        )

    def run_sync(self, stop_after=None, stop=None):
        def translate(text, *rest):
            self.calls.append(text)
            if stop_after is not None and len(self.calls) > stop_after:
                raise FatalApiError("Arrearage")
            if stop is not None and len(self.calls) == stop:
                BUDGET.deadline = 0.0
            return "译" + text

        report = Report()
        sync_surface(self.surface(), translate, report, None, None, 1)
        return report

    def assert_resumes(self, report):
        self.assertEqual(self.store["de"], {f"k{i}": f"译text {i}" for i in range(3)})
        self.assertEqual(self.store["ja"], {"k0": "译text 0"})
        self.assertEqual(set(json.loads(self.lock_path.read_text())["locales"]["ja"]), {"k0"})
        self.assertEqual(report.failures, [])
        self.assertEqual(report.rows[1][2]["deferred"], 2)
        BUDGET.start(0)
        self.calls = []
        self.run_sync()
        self.assertEqual(self.calls, ["text 1", "text 2"])
        self.assertEqual(len(self.store["ja"]), 3)
        self.calls = []
        self.run_sync()
        self.assertEqual(self.calls, [])

    def test_time_budget_keeps_finished_items(self):
        self.assert_resumes(self.run_sync(stop=4))

    def test_fatal_error_keeps_finished_items(self):
        report = self.run_sync(stop_after=4)
        self.assertIsNotNone(BUDGET.fatal)
        self.assertEqual(len(self.calls), 5)
        self.assert_resumes(report)

    def test_docs_finish_current_page_and_fix_anchors_next_round(self):
        root = Path(self.dir.name) / "docs"
        (root / "en").mkdir(parents=True)
        (root / "en" / "a.md").write_text("---\ntitle: A\n---\n\nSee [b](/docs/en/b/#setup).\n\nMore.\n", encoding="utf-8")
        (root / "en" / "b.md").write_text("---\ntitle: B\n---\n\n## Setup\n", encoding="utf-8")

        def translate(text, *rest):
            BUDGET.deadline = 0.0
            return "译" + text

        with mock.patch.object(docs, "DOCS", root), mock.patch.object(docs, "ROOT", root):
            report = Report()
            docs._sync_docs_lang("de", config(), translate, report, None, 1)
            page = root / "de" / "a.md"
            self.assertIn("译More.", page.read_text(encoding="utf-8"))
            self.assertIn("/docs/de/b/#setup", page.read_text(encoding="utf-8"))
            self.assertFalse((root / "de" / "b.md").exists())
            self.assertEqual(report.rows[0][2]["deferred"], 1)
            BUDGET.start(0)
            docs._sync_docs_lang("de", config(), translate, Report(), None, 1)
            self.assertTrue((root / "de" / "b.md").exists())
            self.assertIn("/docs/de/b/#译setup", page.read_text(encoding="utf-8"))


class QwenErrorTest(unittest.TestCase):
    def test_retry_after_seconds_and_http_date(self):
        self.assertEqual(retry_after_seconds("30"), 30.0)
        later = email.utils.format_datetime(datetime.now(timezone.utc) + timedelta(seconds=90), usegmt=True)
        self.assertAlmostEqual(retry_after_seconds(later), 90.0, delta=2.0)
        for value in (None, "", "soon", "nan", "-5", "Mon, 01 Jan 2001 00:00:00 GMT"):
            self.assertEqual(retry_after_seconds(value), 0.0, value)

    def test_error_codes_flag_account_states_only(self):
        arrearage = '{"error": {"code": "Arrearage", "type": "Arrearage", "message": "Access denied"}}'
        throttled = '{"error": {"code": "insufficient_quota", "type": "insufficient_quota"}}'
        self.assertTrue(FATAL_ERROR_CODES.intersection(error_codes(arrearage)))
        self.assertTrue(FATAL_ERROR_CODES.intersection(error_codes('{"code": "AllocationQuota.FreeTierOnly"}')))
        self.assertFalse(FATAL_ERROR_CODES.intersection(error_codes(throttled)))
        self.assertEqual(error_codes("<html>busy</html>"), [])


class TsCatalogTest(unittest.TestCase):
    def test_roundtrip_without_changes(self):
        catalog = TsCatalog.parse(TS, "ru.ts")
        self.assertEqual(catalog.values["long"][:6], "A long")
        self.assertEqual(catalog.render(catalog.values, list(catalog.values), set()), TS)

    def test_insert_rewrite_delete(self):
        catalog = TsCatalog.parse(TS, "ru.ts")
        values = dict(catalog.values, a='Новый "A"', b="B", first="F")
        rendered = catalog.render(values, ["first", "a", "b", "long"], {"a", "b", "first"})
        self.assertIn('= {\n  "first": "F",\n  // Header\n  "a": "Новый \\"A\\"",\n  "b": "B",\n  "long":\n', rendered)
        self.assertNotIn('"c"', rendered)
        self.assertEqual(TsCatalog.parse(rendered, "ru.ts").values["a"], 'Новый "A"')


class DocsTest(unittest.TestCase):
    def test_segment_masks_code_and_rewrites_links(self):
        draft = DocDraft(config(), MemoryPool([]), "doc")
        render = draft.segment("Run `fluxdown add` then see [the API](/docs/en/api/overview/#auth) or https://x.dev/a.")
        from common import run_units

        results, failures = run_units(fake_translate, draft.units, 1)
        self.assertEqual(failures, {})
        self.assertEqual(
            render(results), "译Run `fluxdown add` then see [译the API](/docs/zh/api/overview/#auth) or https://x.dev/a."
        )

    def test_links_point_at_target_language(self):
        draft = DocDraft(config(), MemoryPool([]), "doc", "zh-tw")
        render = draft.segment("See [the API](/docs/en/api/overview/#auth).")
        from common import run_units

        results, _ = run_units(fake_translate, draft.units, 1)
        self.assertEqual(render(results), "译See [译the API](/docs/zh-tw/api/overview/#auth).")

    def test_block_kinds(self):
        draft = DocDraft(config(), MemoryPool([]), "doc")
        table = draft.block("| Field | Rules |\n|---|---|\n| `id` | Must be `x \\| y` |")
        code = draft.block("```bash\nfluxdown add url\n```")
        listing = draft.block("- **Bold** item\n  1. nested")
        from common import run_units

        results, _ = run_units(fake_translate, draft.units, 1)
        self.assertEqual(table(results), "| 译Field | 译Rules |\n|---|---|\n| `id` | 译Must be `x \\| y` |")
        self.assertEqual(code(results), "```bash\nfluxdown add url\n```")
        self.assertEqual(listing(results), "- 译**Bold** item\n  1. 译nested")

    def test_heading_slugs_follow_github_slugger(self):
        body = "# Hi\n## MCP（Model Context Protocol）\n```\n# not heading\n```\n## curl 示例\n## Hi"
        self.assertEqual(heading_slugs(body), ["hi", "mcpmodel-context-protocol", "curl-示例", "hi-1"])

    def test_render_reuses_unchanged_blocks_and_maps_anchors(self):
        en = "---\ntitle: Guide\norder: 2\n---\n\n## Setup\n\nKeep me.\n\nSee [setup](#setup).\n"
        old = "---\ntitle: Guide\norder: 2\n---\n\n## Setup\n\nKeep me.\n"
        zh = '---\ntitle: 指南\norder: 2\nsourceHash: "old"\n---\n\n## 安装\n\n保留我。\n'
        plan = DocPlan(DOCS / "en" / "x.md", DOCS / "zh" / "x.md", en, old, zh, {0: "## 安装", 1: "保留我。"}, None)
        text, failures, fresh = render_doc(plan, config(), fake_translate, 1)
        self.assertEqual(failures, {})
        self.assertEqual(fresh, [2])
        final = map_anchors(text, fresh, en, {}, "zh")
        self.assertIn("title: 指南\norder: 2\nsourceHash:", final)
        self.assertTrue(final.endswith("## 安装\n\n保留我。\n\n译See [译setup](#安装).\n"))

    def test_align_blocks_anchors_on_shared_tokens_and_skips_ambiguous_gaps(self):
        en = [
            "## Install FluxDown",
            "Run `fluxdown add` with --local.",
            "Pick a folder.",
            "```sh\nfluxdown add URL --local\n```",
            "See [setup](/docs/en/setup/#top).",
        ]
        zh = [
            "## 安装 FluxDown",
            "运行 `fluxdown add`，加上 --local。",
            "选择文件夹。",
            "补充说明。",
            "```sh\nfluxdown add URL --local\n```",
            "参见[安装](/docs/zh/setup/#顶部)。",
        ]
        # en[2] 落在两边块数不同的空档里（zh 多出一段），对应关系不确定 → 不复用。
        self.assertEqual(align_blocks(en, zh), {0: 0, 1: 1, 3: 4, 4: 5})


if __name__ == "__main__":
    unittest.main()
