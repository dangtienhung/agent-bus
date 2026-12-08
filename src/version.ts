import { createRequire } from "node:module";

// dist/version.js → ../package.json is the package root in both the repo and an npm install.
const pkg = createRequire(import.meta.url)("../package.json") as { version: string };

export const VERSION = pkg.version;
