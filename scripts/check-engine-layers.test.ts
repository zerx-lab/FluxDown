import { expect, test } from "bun:test";
import { buildGraph, compare, findViolations } from "./check-engine-layers";

const LAYERS = [
  ["low", "types util"],
  ["high", "app plugin"],
  ["facade", "lib"],
] as const;

function graph(files: Record<string, string>) {
  const base = {
    "src/lib.rs": "pub mod types; mod util; pub mod app; mod plugin;\npub use app::{Manager, inner::Deep as Renamed};",
    "src/types.rs": "",
    "src/util.rs": "",
    "src/app.rs": "",
    "src/plugin/mod.rs": "",
  };
  const sources: Record<string, string> = { ...base, ...files };
  return buildGraph("src", (path) => sources[path]);
}

const upward = (files: Record<string, string>) => findViolations(graph(files), LAYERS).upward;

test("向下依赖不算违规", () => {
  expect(upward({ "src/app.rs": "use crate::types::A; fn f() { crate::util::g(); }" })).toEqual([]);
});

test.each([
  ["直接路径", "fn f() { crate::app::run(); }"],
  ["嵌套 use", "use crate::{util::x, app::{self, inner::{A, B}}};"],
  ["super", "use super::app::Manager;"],
  ["内联模块里的 super", "mod nested { fn f() { super::super::app::run(); } }"],
  ["pub use", "pub use crate::app::Manager;"],
  ["self::super", "fn f() { self::super::app::run(); }"],
  ["分组里的 super", "mod nested { use super::{super::app::X, Y}; }"],
  ["cfg(any(test, ..))", '#[cfg(all(unix, any(test, feature = "bt")))]\nuse crate::app::A;'],
  ["lib.rs 重导出", "use crate::Manager;"],
  ["lib.rs 改名重导出", "fn f(_: crate::Renamed) {}"],
  ["字符串与生命周期之后", "fn f<'a>(_: &'a str) { let _ = ('\"', \"// }\", r#\"\"{\"#); crate::app::run(); }"],
])("识别反向依赖：%s", (_, source) => {
  expect(upward({ "src/types.rs": source })).toEqual(["types -> app"]);
});

test.each([
  ["注释", "// crate::app::x\n/* a /* crate::app::y */ crate::app::z */"],
  ["字符串", 'const A: &str = "crate::app::x"; const B: &str = r#"crate::app::"y""#;'],
  ["测试模块", "#[cfg(test)]\nmod tests { use crate::app::*; }"],
  ["缩进的 cfg(test)", "impl A {\n    #[cfg(all(test, unix))]\n    #[allow(x)]\n    fn t() { crate::app::run(); }\n}"],
  ["自己的子模块", "mod nested { use super::super::types::A; use super::B; }"],
])("忽略%s", (_, source) => {
  expect(upward({ "src/types.rs": source })).toEqual([]);
});

test("cfg(not(test)) 仍是正式代码", () => {
  expect(upward({ "src/types.rs": "#[cfg(all(unix, not(test)))]\nuse crate::app::A;" })).toEqual(["types -> app"]);
});

test("path 属性指向的文件按声明处的模块解析", () => {
  const files = {
    "src/plugin/mod.rs": "mod manager;",
    "src/plugin/manager.rs": '#[path = "routing.rs"]\nmod routing;',
    "src/plugin/routing.rs": "use super::super::Host; use super::super::super::app::A;",
  };
  expect([...(graph(files).edges.get("plugin") ?? [])]).toEqual(["app"]);
});

test("同层环", () => {
  const files = { "src/types.rs": "use crate::util::A;", "src/util.rs": "use crate::types::B;" };
  expect(findViolations(graph(files), LAYERS).cycles).toEqual([["types", "util"]]);
});

test("未登记层级的模块报错", () => {
  const files = { "src/lib.rs": "mod types; mod util; mod app; mod plugin; mod extra;", "src/extra.rs": "" };
  expect(() => findViolations(graph(files), LAYERS)).toThrow("extra");
});

test("基线只减不增", () => {
  const known = { upward: ["types -> app"], cycles: [] };
  expect(compare(known, known)).toEqual([]);
  expect(compare({ upward: [...known.upward, "util -> app"], cycles: [] }, known)).toEqual(["新增向上依赖：util -> app"]);
  expect(compare({ upward: [], cycles: [] }, known)).toHaveLength(1);
});
