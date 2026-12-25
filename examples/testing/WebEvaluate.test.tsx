import { open, test } from "nsh/test";

test("ArkWeb evaluates scripts, promises and messages", async () => {
  const app = await open("./WebEvaluate.tsx");
  await app.waitFor("Eval: pass", { timeout: 20000 });
});
