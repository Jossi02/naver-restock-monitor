import { execFileSync } from "node:child_process";
import { join } from "node:path";
const run = (command, args) => execFileSync(command, args, { stdio: "inherit" });
const target = "wasm32-unknown-unknown";
run("cargo", ["build", "--locked", "--target", target, "--release"]);
run("wasm-bindgen", [
  "--target",
  "web",
  "--no-typescript",
  "--out-dir",
  "pkg",
  join(process.env.CARGO_TARGET_DIR || "target", target, "release", "restock_worker.wasm"),
]);
