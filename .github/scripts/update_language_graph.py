import html
import json
import os
import re
from pathlib import Path
from urllib.request import Request, urlopen


LANGUAGE_ICONS = {
    "Rust": "rust/rust-original.svg",
    "Python": "python/python-original.svg",
    "JavaScript": "javascript/javascript-original.svg",
    "Java": "java/java-original.svg",
    "Go": "go/go-original.svg",
    "C": "c/c-original.svg",
    "C++": "cplusplus/cplusplus-original.svg",
    "C#": "csharp/csharp-original.svg",
    "Ruby": "ruby/ruby-original.svg",
    "Lua": "lua/lua-original.svg",
    "Haskell": "haskell/haskell-original.svg",
}
DEVICON_BASE = "https://cdn.jsdelivr.net/gh/devicons/devicon@latest/icons"
START_MARKER = "<!-- LANGUAGE-SHARE:START -->"
END_MARKER = "<!-- LANGUAGE-SHARE:END -->"
BAR_WIDTH = 24


def fetch_language_bytes() -> dict[str, int]:
    repository = os.environ.get("GITHUB_REPOSITORY")
    if not repository:
        raise RuntimeError("GITHUB_REPOSITORY is not set")

    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "mfep-language-graph",
    }
    token = os.environ.get("GH_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"

    request = Request(
        f"https://api.github.com/repos/{repository}/languages",
        headers=headers,
    )
    with urlopen(request, timeout=30) as response:
        language_bytes = json.load(response)
    if not isinstance(language_bytes, dict):
        raise RuntimeError("GitHub returned an unexpected language statistics response")
    return language_bytes


def render_language_graph(language_bytes: dict[str, int]) -> str:
    supported_languages = set(LANGUAGE_ICONS)
    detected_languages = {
        name: int(size)
        for name, size in language_bytes.items()
        if isinstance(size, int) and size >= 0
    }
    total_bytes = sum(detected_languages.values())
    if total_bytes <= 0:
        raise RuntimeError("GitHub reported no source-language bytes")

    languages = supported_languages | set(detected_languages)
    shares = {
        name: detected_languages.get(name, 0) * 100.0 / total_bytes
        for name in languages
    }
    ordered_languages = sorted(
        languages,
        key=lambda name: (-detected_languages.get(name, 0), name.casefold()),
    )

    lines = [
        "_Automatically generated from GitHub language statistics. The percentages "
        "are based on source bytes._",
        "",
        "| Language | Source bytes | Share | Distribution |",
        "| --- | ---: | ---: | --- |",
    ]

    for language in ordered_languages:
        byte_count = detected_languages.get(language, 0)
        share = shares[language]
        filled = round(share * BAR_WIDTH / 100)
        if byte_count and filled == 0:
            filled = 1
        bar = "#" * filled + "." * (BAR_WIDTH - filled)
        icon_path = LANGUAGE_ICONS.get(language)
        if icon_path:
            icon = (
                f'<img src="{DEVICON_BASE}/{icon_path}" width="20" height="20" '
                f'alt="{html.escape(language, quote=True)}">'
            )
        else:
            icon = "💻"
        lines.append(
            f"| {icon} {html.escape(language)} | {byte_count:,} | "
            f"{share:.2f}% | `{bar}` |"
        )

    lines.extend(["", "```mermaid", "pie showData", "    title Source-language share"])
    for language in ordered_languages:
        share = shares[language]
        if share > 0:
            label = json.dumps(f"{language} — {share:.2f}%", ensure_ascii=False)
            lines.append(f"    {label} : {share:.2f}")
    lines.append("```")
    return "\n".join(lines)


def update_readme(graph: str) -> None:
    repository_root = Path(__file__).resolve().parents[2]
    readme_path = repository_root / "README.md"
    raw = readme_path.read_bytes()
    try:
        readme = raw.decode("utf-8")
    except UnicodeDecodeError:
        readme = raw.decode("cp1252")
    marker_pattern = re.compile(
        re.escape(START_MARKER) + r".*?" + re.escape(END_MARKER),
        re.DOTALL,
    )
    replacement = f"{START_MARKER}\n{graph}\n{END_MARKER}"
    updated_readme, replacements = marker_pattern.subn(lambda _: replacement, readme)
    if replacements != 1:
        raise RuntimeError("Expected exactly one language graph marker pair in README.md")
    if updated_readme != readme:
        readme_path.write_text(updated_readme, encoding="utf-8", newline="")


if __name__ == "__main__":
    update_readme(render_language_graph(fetch_language_bytes()))
