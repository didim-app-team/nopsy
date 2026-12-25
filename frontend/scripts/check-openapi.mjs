import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const currentJson = readFileSync(resolve(root, "openapi.json"), "utf8");
const freshJson = execFileSync(
  "cargo",
  ["run", "--quiet", "--manifest-path", resolve(root, "../Cargo.toml"), "-p", "nopsy-admin", "--", "openapi"],
  { encoding: "utf8" },
);

if (JSON.stringify(JSON.parse(currentJson)) !== JSON.stringify(JSON.parse(freshJson))) {
  console.error("frontend/openapi.json is out of date with crates/nopsy-admin. Run `npm run generate:api`.");
  process.exit(1);
}
console.log("OpenAPI schema is in sync.");
