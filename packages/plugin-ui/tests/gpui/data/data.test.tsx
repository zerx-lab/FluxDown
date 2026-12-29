import { type AccessibilityNode, expect, test } from "nsh/test";
import { scenario } from "./open";

test("tables draw typed parts and reject wrong children", async () => {
  const app = await scenario("tables");
  await app.waitFor("text:最近下载");
  const text = app.texts().join("\n");
  expect(text).toContain("合计 2 个文件");
  expect(text).toContain("base-b");
  expect(text).toContain("child:Table accepts only registered TableHeader or TableBody or TableFooter or TableCaption children; received an ordinary element");
  expect(text).toContain("row:TableRow accepts only registered TableHead or TableCell children; received TableRow");
  expect(text).toContain("span:col_span(span) expects a positive integer");
  expect(text).toContain("size:Table.size(size) expects a size literal");
});

test("data table builds only visible rows of 10000", async () => {
  const app = await scenario("datatable");
  await app.waitFor("text:file-0.bin");
  await app.press("id:count");
  const built = Number(app.texts().find((line) => line.startsWith("built="))!.slice(6));
  console.log(`datatable rows built of 10000: ${built}`);
  expect(built).toBeGreaterThan(0);
  expect(built).toBeLessThan(60);
  expect(app.texts().join("\n")).toContain("duplicate:DataTableState column keys must be unique");
  expect(app.shows("text:file-500.bin")).toBe(false);
});

test("tree expands, collapses and keeps disabled items", async () => {
  const app = await scenario("tree");
  await app.waitFor("text:main.rs");
  expect(app.shows("text:README.md")).toBe(false);
  await app.press("text:docs");
  await app.waitFor("text:README.md");
  await app.press("text:src");
  await app.waitFor("text:main.rs", { state: "gone" });
  expect(app.texts().join("\n")).toContain("child:Tree accepts only registered TreeItem children; received an ordinary element");
});

test("rows and options mutated in place redraw after notify", async () => {
  const app = await scenario("snapshot");
  await app.waitFor("text:cell:alpha");
  await app.press("id:push");
  await app.waitFor("text:cell:beta");
  await app.waitFor("text:item:beta");
  await app.press("id:edit");
  await app.waitFor("text:cell:renamed");
  await app.waitFor("text:item:renamed");
  // 弹层开着时行内容才变（标题与键不变）。
  await app.press("id:later");
  await app.press("label:请选择…");
  await app.waitFor("text:row:first");
  await app.waitFor("text:row:live");
  // 图表行回调也拿到了外层 `cx`。
  await app.waitFor("text:bar");
});

test("rows callbacks that fail show the native error in place", async () => {
  const app = await scenario("errors");
  await app.waitFor("text:DataTable rows callback must return an array of rows: component delegate snapshot callback must return an array of rows");
  await app.waitFor("text:Failed to snapshot List rows: component delegate snapshot callback must return an array of rows");
  await app.waitFor("text:Failed to render List row: boom");
});

test("table and message list keep their position across a remount", async () => {
  const app = await scenario("retention");
  const visible = () => app.texts().filter((line) => /^(cell:|msg-|old-)/.test(line));
  await app.waitFor("text:cell:row-2");
  await app.press("text:cell:row-2");
  await app.wheel("text:cell:row-2", { y: 600 });
  await app.wheel("text:msg-29", { y: -600 });
  const before = visible();
  expect(before).not.toContain("cell:row-0");
  expect(before).not.toContain("msg-29");
  await app.press("id:hide");
  await app.press("id:hide");
  expect(visible()).toEqual(before);
  await app.press("id:read");
  await app.waitFor("text:following=false");
  // 隐藏期间前插：挂回来仍停在原来那几条。
  await app.press("id:hide");
  await app.press("id:prepend");
  await app.press("id:hide");
  expect(visible()).toEqual(before);
  // 选中行滚回视野后仍是选中的。
  await app.wheel("text:cell:row-20", { y: -600 });
  const selected = (node: AccessibilityNode): string[] => [...(node.selected ? [node.name] : []), ...node.children.flatMap(selected)];
  expect(selected(app.accessibility()!)).toContain("cell:row-2");
});

test("tree keeps the expansion each item has, and reads expanded only for new ids", async () => {
  const app = await scenario("treeState");
  await app.waitFor("text:a-leaf");
  await app.press("id:prepend");
  await app.waitFor("text:z-leaf");
  expect(app.shows("text:a-leaf")).toBe(true);
  await app.press("text:z");
  await app.waitFor("text:z-leaf", { state: "gone" });
  await app.press("id:remove");
  await app.press("id:prepend");
  await app.waitFor("text:z-leaf");
});

test("dock dump and load take the values at the time of the call", async () => {
  const app = await scenario("dockSnapshot");
  await app.waitFor("text:panel body");
  await app.press("id:dump");
  expect(app.texts().join("\n")).toContain('"title":"kept"');
  await app.press("id:add");
  await app.waitFor("text:tabs=2");
  await app.press("id:load");
  await app.waitFor("text:tabs=1");
});

test("resizable, grid and scroll report events with script arguments", async () => {
  const app = await scenario("layout");
  await app.waitFor("text:card a");
  const text = app.texts().join("\n");
  expect(text).toContain("panel:Resizable accepts only registered ResizablePanel children; received an ordinary element");
  expect(text).toContain("range:size_range maximum must be greater than or equal to its minimum");
  expect(text).toContain("axis:axis expects vertical, horizontal, or both");
  expect(text).not.toContain("hidden pane");
  await app.press("text:card a");
  await app.waitFor("text:events=select:a");
  await app.keyboard.press("arrowdown");
  await app.press("text:card b");
  await app.drag("text:card b", { x: -400, y: 0 });
  await app.waitUntil(() => app.texts().some((line) => line.startsWith("events=") && line.includes("change:") && line.includes("b,0,0,2,2")));
  await app.drag("id:split >> label:Resize >> nth=0", { x: 60, y: 0 });
  await app.waitUntil(() => app.texts().some((line) => line.includes("resize:2:true")));
});

test("dock selects, closes, toggles, resizes and restores layouts", async () => {
  const app = await scenario("dock");
  const status = () => app.texts().find((line) => line.startsWith("changes=")) ?? "";
  await app.waitFor("text:body of app");
  expect(app.texts().join("\n")).toContain('event:unknown dock event `other`; the only one is "layout_changed"');
  await app.waitFor("text:body of files");
  await app.press("id:tab-main");
  await app.waitFor("text:body of main");
  expect(app.shows("text:body of app")).toBe(false);
  await app.press("id:dump");
  await app.press("id:close-main");
  await app.waitFor("text:body of app");
  expect(app.shows("id:tab-main")).toBe(false);
  await app.press("id:toggle");
  await app.waitFor("text:body of files", { state: "gone" });
  await app.waitUntil(() => status().includes("left=180 open=false"));
  await app.press("id:toggle");
  await app.waitFor("text:body of files");
  await app.drag("id:resize", { x: 60, y: 0 });
  await app.waitUntil(() => status().includes("left=240 open=true"));
  await app.press("id:load");
  await app.waitFor("id:tab-main");
  await app.waitUntil(() => status().includes("left=180 open=true"));
  await app.waitFor("text:body of main");
  await app.press("id:show");
  await app.waitUntil(() => app.texts().some((line) => line.startsWith("layout={") && line.includes('"panel_name":"shell:t@t/main"') && line.includes('"version":3')));
  // 把一个标签拖到中心内容区右侧，分出第二组。
  await app.press("id:tab-app");
  await app.drag("id:tab-main", { x: 480, y: 120 }, { hold: 700 });
  await app.waitFor("id:bar-main");
  await app.waitFor("id:bar-app");
  await app.waitFor("text:body of app");
  await app.waitFor("text:body of main");
});
