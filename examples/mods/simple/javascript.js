const readline = require("node:readline");
const input = readline.createInterface({ input: process.stdin });
input.on("line", () => {
  process.stdout.write('{"status":"ready","module":"simple_javascript"}\n');
});
