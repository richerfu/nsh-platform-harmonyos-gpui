import { expect, open, test } from "nsh/test";

test("increment and reset the counter", async () => {
  const app = await open("./App.tsx");
  await app.press("Reset");
  await app.press("Add one");
  await app.press("Add one");
  await app.waitFor("2");
  expect(app.texts()).toContain("2");
  await app.press("Reset");
  await app.waitFor("0");
  expect(app.texts()).toContain("0");
});
