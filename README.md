# Writing MFEP modules

MFEP loads one module per source file from `backend/mod/` (or a `mods/`
directory next to the executable). The filename without its extension is the module name.
Modules communicate with the kernel using newline-delimited JSON over stdin and
stdout: read one JSON object per line and write exactly one JSON response per
line. Send diagnostics to stderr, not stdout.

Supported source extensions and runtimes:

| Language | Extensions | Runtime or compiler |
| --- | --- | --- |
| Python | `.py` | `python` / `python3` |
| JavaScript | `.js`, `.mjs`, `.cjs` | Node.js |
| Java | `.java` | Java 11+ source-file mode |
| Go | `.go` | Go toolchain |
| C | `.c` | GCC |
| C++ | `.cc`, `.cpp`, `.cxx` | G++ |
| C# | `.cs` | .NET 8 SDK |
| Ruby | `.rb` | Ruby |
| Lua | `.lua` | Lua |
| Haskell | `.hs` | `runghc` |

The kernel sends `{"cmd":"__health__"}` during startup. Respond with a JSON
object such as `{"status":"ready","module":"example"}`. Subsequent requests are
available to the selected module in the Plugins tab or through the Python
frontend's `KernelBridge.send(module_name, payload)` method.

Module names must be unique regardless of extension. `log` and `update` are
reserved for built-in modules. The source file and its required language
runtime/compiler must be available on the machine running MFEP. C# modules are
built as standalone .NET 8 projects on startup; C and C++ modules are compiled
into `backend/data/mod_build/`.


### This readme is ai-generated
