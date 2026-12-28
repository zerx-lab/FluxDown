import { expect, test } from "nsh/test";
import { scenario } from "./open";

test("every declared member of the data group exports exists", async () => {
  const app = await scenario("coverage");
  await app.waitUntil(() => app.texts().some((line) => line.startsWith("coverage:")));
  expect(app.texts().filter((line) => line.startsWith("missing:"))).toEqual([]);
});
