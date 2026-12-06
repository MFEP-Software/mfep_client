const readline = require("node:readline");
const { reply } = require("./data.js");
const input = readline.createInterface({ input: process.stdin });
input.on("line", () => process.stdout.write(reply() + "\n"));
