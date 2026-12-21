import assert from "node:assert/strict";
import test from "node:test";
import { packageViolations } from "./check.mjs";
test("a package matches the release record and takes no local path dependency", () => {
  const manifest = {
    name: "@battersea/flow",
    version: "2.3.4",
    dependencies: { sibling: "file:../sibling" },
  };
  const release = { version: manifest.version, npm: { [manifest.name]: [] } };
  assert.ok(packageViolations(manifest, release).length);
  delete manifest.dependencies;
  assert.deepEqual(packageViolations(manifest, release), []);
  manifest.version = "2.3.5";
  assert.ok(packageViolations(manifest, release).length);
});
