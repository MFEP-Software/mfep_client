import html
from datetime import datetime, timezone
import json
import os
import re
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


def render_language_graph(language_bytes: dict[str, int], history: list[dict] | None = None) -> str:
    detected_languages = {
        name: int(size)
        for name, size in language_bytes.items()
        if isinstance(size, int) and size >= 0
    }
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
        "_Repository source-code languages, measured by GitHub in bytes. "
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

    pie_languages = [name for name in ordered_languages if shares[name] > 0]
    theme = {
        f"pie{index}": GRAPH_COLORS.get(name, "#94a3b8")
        for index, name in enumerate(pie_languages, 1)
    }
    lines.extend([
        "",
        "```mermaid",
        f"%%{{init: {{\"theme\":\"base\",\"themeVariables\":{json.dumps(theme)}}}}}%%",
        "pie showData",
        '    title "Repository language share"',
    ])
    for language in pie_languages:
        label = json.dumps(f"{language} ({shares[language]:.1f}%)", ensure_ascii=False)
        lines.append(f"    {label} : {shares[language]:.4f}")
    lines.append("```")
    if history:
        timeline = history[-12:]
        names = sorted({name for point in timeline for name, value in point["languages"].items() if value > 0})
        if names:
            labels = [point["week"] for point in timeline]
            totals = [sum(point["languages"].values()) for point in timeline]
            lines.extend(["", "### Language share over time", "", "The workflow stores one snapshot per week (up to 52 weeks). Trend charts appear after the next weekly snapshot."])
            if len(timeline) > 1:
                top_names = sorted(names, key=lambda name: timeline[-1]["languages"].get(name, 0), reverse=True)[:4]
                for name in top_names:
                    values = [round(point["languages"].get(name, 0) * 100 / total, 2) if total else 0 for point, total in zip(timeline, totals)]
                    lines.extend(["", f"#### {html.escape(name)} share", "", "```mermaid", "xychart-beta", f"    title \"{html.escape(name)} share by week (%)\"", f"    x-axis {json.dumps(labels)}", "    y-axis \"Share (%)\" 0 --> 100", f"    line {json.dumps(values)}", "```"])
            lines.extend(["", "| Language | Latest share | Change since first snapshot |", "| --- | ---: | ---: |"])
            latest_total = totals[-1]
            first_total = totals[0]
            for name in names:
                latest = timeline[-1]["languages"].get(name, 0) * 100 / latest_total if latest_total else 0
                first = timeline[0]["languages"].get(name, 0) * 100 / first_total if first_total else 0
                lines.append(f"| {html.escape(name)} | {latest:.2f}% | {latest-first:+.2f} pp |")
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


def update_history(language_bytes: dict[str, int]) -> list[dict]:
    path = Path(__file__).resolve().parents[1] / "data" / "language-history.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.exists():
        history = json.loads(path.read_text(encoding="utf-8"))
    else:
        history = []
    week = datetime.now(timezone.utc).strftime("%G-W%V")
    snapshot = {"week": week, "languages": {name: int(size) for name, size in language_bytes.items() if isinstance(size, int) and size >= 0}}
    if history and history[-1].get("week") == week:
        history[-1] = snapshot
    else:
        history.append(snapshot)
    history = history[-52:]
    path.write_text(json.dumps(history, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return history


if __name__ == "__main__":
    stats = fetch_language_bytes()
    history = update_history(stats)
    update_readme(render_language_graph(stats, history))
