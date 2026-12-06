const load = eval("require") as (name: string) => any;
const readline = load("node:readline");
const { reply } = load("./data.js");
const input = readline.createInterface({ input: (globalThis as any).process.stdin });
input.on("line", () => console.log(reply()));
