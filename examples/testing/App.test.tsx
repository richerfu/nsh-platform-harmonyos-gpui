import { expect, open, test } from "nsh/test";

test("reports the same platform name as the ArkUI backend", async () => {
  const app = await open("./App.tsx");
  expect(app.texts()).toContain("harmonyos");
});
