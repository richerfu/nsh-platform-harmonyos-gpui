import { expect, open, test } from "nsh/test";

test("polygon hit testing, scoped texts and layout tree", async () => {
  const app = await open("./Clip.tsx");
  expect(app.texts("id:result")).toEqual(["Hit: none"]);
  const nodes = app.layoutTree();
  while (nodes.length && nodes[0].testID !== "square") {
    nodes.push(...nodes.shift()!.children);
  }
  const square = nodes[0];
  expect(square.testID).toBe("square");
  expect(square.children[1].testID).toBe("triangle");
  expect(square.children[1].frame).toEqual(square.frame);
  await app.press("id:triangle", { position: { x: 20, y: 20 } });
  await app.waitFor("Hit: triangle");
  await app.press("id:background", { position: { x: 100, y: 100 } });
  await app.waitFor("Hit: square");
  expect(app.texts("id:result")).toEqual(["Hit: square"]);
});
