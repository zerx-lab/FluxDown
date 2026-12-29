import { expect, test } from "nsh/test";
import { createScroller, createScrollMemory } from "../pageScroll";

// 系统标题栏盖在内容上面：指定从 0 开始，页面开头就在标题栏底下。
test("停在顶部的页面不指定从哪里开始，由滚动视图让开标题栏", () => {
  const memory = createScrollMemory();
  expect(createScroller(memory).start).toBeUndefined();

  // iOS 停在顶部时位置是负的标题栏高度。
  const scroller = createScroller(memory);
  scroller.onDragStart();
  scroller.onRest(-116);
  expect(createScroller(memory).start).toBeUndefined();
});

test("滚动过的页面重建后回到原处；回过顶部就从头开始", () => {
  const memory = createScrollMemory();
  const scroller = createScroller(memory);
  scroller.onDragStart();
  scroller.onRest(420);
  expect(createScroller(memory).start).toEqual({ y: 420 });

  scroller.toTop();
  expect(createScroller(memory).start).toBeUndefined();
});
