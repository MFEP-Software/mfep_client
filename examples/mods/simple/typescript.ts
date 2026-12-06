const readline = eval("require")("node:readline") as any;
const input = readline.createInterface({ input: (globalThis as any).process.stdin });
input.on("line", () => {
  console.log('{"status":"ready","module":"simple_typescript"}');
});
