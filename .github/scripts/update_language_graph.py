import html
import json
import os
import re
import subprocess
from pathlib import Path
from urllib.request import Request, urlopen


LANGUAGE_ICONS = {
    "Rust": "rust/rust-original.svg",
    "Python": "python/python-original.svg",
    "JavaScript": "javascript/javascript-original.svg",
    "TypeScript": "typescript/typescript-original.svg",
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
GRAPH_COLORS = {
    "JavaScript": "#f1e05a",
    "TypeScript": "#3178c6",
    "Python": "#3572a5",
    "Rust": "#dea584",
    "Haskell": "#5e5086",
    "C#": "#178600",
    "C": "#555555",
    "C++": "#f34b7d",
    "Go": "#00add8",
    "Ruby": "#701516",
    "Java": "#b07219",
    "Lua": "#000080",
}
MIN_PIE_SHARE = 1.0
OTHER_COLOR = "#94a3b8"
START_MARKER = "<!-- LANGUAGE-SHARE:START -->"
END_MARKER = "<!-- LANGUAGE-SHARE:END -->"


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


def tracked_go_bytes(repository_root: Path) -> int:
    """Count tracked Go files as a fallback while GitHub Linguist catches up."""
    paths = subprocess.check_output(
        ["git", "-C", str(repository_root), "ls-files", "-z", "--", "*.go"]
    ).split(b"\0")
    return sum(
        (repository_root / os.fsdecode(path)).stat().st_size
        for path in paths
        if path
    )


def render_language_graph(
    language_bytes: dict[str, int], local_go_bytes: int = 0
) -> str:
    detected_languages = {
        name: int(size)
        for name, size in language_bytes.items()
        if isinstance(size, int) and size >= 0
    }
    # GitHub refreshes Linguist results asynchronously. Until it catches up,
    # keep recently added tracked Go modules represented in the generated graph.
    detected_languages["Go"] = max(detected_languages.get("Go", 0), local_go_bytes)
    total_bytes = sum(detected_languages.values())
    if total_bytes <= 0:
        raise RuntimeError("GitHub reported no source-language bytes")

    languages = set(detected_languages)
    shares = {
        name: detected_languages.get(name, 0) * 100.0 / total_bytes
        for name in languages
    }
    ordered_languages = sorted(
        languages,
        key=lambda name: (-detected_languages.get(name, 0), name.casefold()),
    )

    lines = [
        "_Repository source-code languages by detected bytes. GitHub language "
        "statistics can lag after pushes; tracked Go source is reconciled locally. "
        "Module runtime support is listed separately below._",
        "",
        "| Language | Source bytes | Share |",
        "| --- | ---: | ---: |",
    ]

    for language in ordered_languages:
        byte_count = detected_languages.get(language, 0)
        share = shares[language]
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
            f"{share:.2f}% |"
        )

    pie_languages = [name for name in ordered_languages if shares[name] >= MIN_PIE_SHARE]
    other_share = sum(
        shares[name] for name in ordered_languages if shares[name] < MIN_PIE_SHARE
    )
    if other_share > 0:
        pie_languages.append("Other languages")
    theme = {
        f"pie{index}": GRAPH_COLORS.get(name, OTHER_COLOR)
        for index, name in enumerate(pie_languages, 1)
    }
    theme.update({
        "darkMode": True,
        "background": "#0b1220",
        "textColor": "#e2e8f0",
        "pieTitleTextColor": "#f8fafc",
        "pieSectionTextColor": "#0f172a",
        "pieLegendTextColor": "#e2e8f0",
        "pieStrokeColor": "#0b1220",
        "pieStrokeWidth": "2px",
    })
    lines.extend([
        "",
        "```mermaid",
        f"%%{{init: {{\"theme\":\"base\",\"themeVariables\":{json.dumps(theme)}}}}}%%",
        "pie",
        '    title "Repository language share"',
    ])
    for language in pie_languages:
        share = other_share if language == "Other languages" else shares[language]
        label = json.dumps(f"{language} ({share:.1f}%)", ensure_ascii=False)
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
    stats = fetch_language_bytes()
    root = Path(__file__).resolve().parents[2]
    update_readme(render_language_graph(stats, tracked_go_bytes(root)))
