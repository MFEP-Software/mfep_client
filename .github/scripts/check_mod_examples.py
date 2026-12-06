#!/usr/bin/env python3
"""Build and exercise the simple and advanced module examples."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[2]
EXAMPLES = ROOT / "examples" / "mods"
LANGS = ["c", "cpp", "ruby", "java", "javascript", "typescript", "go", "python", "rust", "haskell", "csharp"]
FILES = {
    "c": "simple_c.c",
    "cpp": "simple_cpp.cpp",
    "ruby": "ruby.rb",
    "java": "simple_java.java",
    "javascript": "javascript.js",
    "typescript": "typescript.ts",
    "go": "simple_go.go",
    "python": "python.py",
    "rust": "simple_rust.rs",
    "haskell": "simple_haskell.hs",
    "csharp": "simple_csharp.cs",
}


def call(args, *, cwd=None, input_text=None):
    done = subprocess.run(
        [str(arg) for arg in args],
        cwd=cwd,
        input=input_text,
        text=True,
        capture_output=True,
        timeout=60,
    )
    if done.returncode:
        raise RuntimeError(
            f"Command failed ({done.returncode}): {' '.join(map(str, args))}\n"
            f"{done.stdout}{done.stderr}"
        )
    return done.stdout


def check_reply(args):
    out = call(args, input_text='{"cmd":"__health__"}\n')
    line = next((line for line in out.splitlines() if line.strip()), "")
    try:
        reply = json.loads(line)
    except json.JSONDecodeError as error:
        raise RuntimeError(f"Module returned invalid JSON: {line!r}") from error
    if reply.get("status") != "ready":
        raise RuntimeError(f"Module did not report ready: {reply}")


def sources(root, ext):
    return sorted((root / "src").rglob(f"*.{ext}"))


def bin_path(folder):
    return folder / ("module.exe" if os.name == "nt" else "module")


def tsc_cmd():
    cli = os.environ.get("MFEP_TYPESCRIPT_CLI")
    return ["node", cli] if cli else ["tsc"]


def build_and_run(lang, module, entry, advanced, work):
    source_dir = module / "src" if advanced else module
    out = work / f"{lang}-{module.name}-{int(advanced)}"
    out.mkdir(parents=True, exist_ok=True)

    if lang == "python":
        cmd = ["python", entry]
    elif lang == "javascript":
        cmd = ["node", entry]
    elif lang == "typescript":
        srcs = sorted(source_dir.glob("*.ts")) + sorted(source_dir.glob("*.tsx"))
        call([
            *tsc_cmd(), "--target", "ES2022", "--module", "commonjs",
            "--moduleResolution", "node", "--jsx", "react-jsx",
            "--skipLibCheck", "--esModuleInterop", "--rootDir", source_dir,
            "--outDir", out, *srcs,
        ])
        js = out / entry.relative_to(source_dir).with_suffix(".js")
        cmd = ["node", js]
    elif lang == "ruby":
        cmd = ["ruby", entry]
    elif lang == "java":
        java_src = sorted(source_dir.glob("*.java"))
        call(["javac", "-d", out, *java_src])
        cmd = ["java", "-cp", out, "Main" if advanced else "simple_java"]
    elif lang == "go":
        go_src = sorted(source_dir.glob("*.go"))
        exe = bin_path(out)
        call(["go", "build", "-o", exe, *go_src], cwd=module)
        cmd = [exe]
    elif lang in {"c", "cpp"}:
        ext = "c" if lang == "c" else "cpp"
        compiler = "gcc" if lang == "c" else "g++"
        native_src = sources(module, ext) if advanced else [entry]
        exe = bin_path(out)
        linker = ["-fuse-ld=bfd"] if os.name == "nt" and shutil.which("ld.bfd.exe") else []
        includes = ["-I", module / "lib"] if advanced else []
        call([compiler, *linker, *includes, *native_src, "-o", exe])
        cmd = [exe]
    elif lang == "rust":
        exe = bin_path(out)
        call(["rustc", "--edition=2021", entry, "-o", exe], cwd=module)
        cmd = [exe]
    elif lang == "haskell":
        exe = bin_path(out)
        srcs = sorted(source_dir.glob("*.hs"))
        call(["ghc", "-outputdir", out / "obj", "-i" + str(module / "lib"), "-o", exe, *srcs])
        cmd = [exe]
    elif lang == "csharp":
        project = module / "advanced_csharp.csproj" if advanced else out / "simple.csproj"
        if not advanced:
            shutil.copy2(entry, out / entry.name)
            project.write_text(
                '<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup>'
                '<OutputType>Exe</OutputType><TargetFramework>net8.0</TargetFramework>'
                '</PropertyGroup></Project>',
                encoding="utf-8",
            )
        output = out / "bin"
        call(["dotnet", "build", project, "-c", "Release", "-o", output])
        dll = "advanced_csharp.dll" if advanced else "simple.dll"
        cmd = ["dotnet", output / dll]
    else:
        raise ValueError(f"Unsupported language: {lang}")

    check_reply(cmd)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--language", choices=LANGS, help="Run only one language")
    args = parser.parse_args()
    langs = [args.language] if args.language else LANGS

    with tempfile.TemporaryDirectory(prefix="mfep-mod-examples-") as temp:
        work = Path(temp)
        for lang in langs:
            simple = EXAMPLES / "simple" / FILES[lang]
            advanced = EXAMPLES / "advanced" / lang
            entry = next((advanced / "src").glob("Main.java")) if lang == "java" else (
                advanced / "src" / f"main.{FILES[lang].rsplit('.', 1)[1]}"
            )
            build_and_run(lang, simple.parent, simple, False, work)
            build_and_run(lang, advanced, entry, True, work)
            print(f"{lang}: simple and advanced examples passed")


if __name__ == "__main__":
    main()
