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
GRAPH_COLORS = ["#8b5cf6", "#38bdf8", "#34d399", "#fbbf24", "#fb7185", "#a3e635", "#22d3ee"]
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


def render_language_graph(language_bytes: dict[str, int]) -> str:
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

    lines.extend(["", "![Repository source-language pie chart](.github/assets/language-share.svg)"])
    return "\n".join(lines)


def render_language_svg(language_bytes: dict[str, int]) -> str:
    values = sorted(
        ((name, int(size)) for name, size in language_bytes.items() if isinstance(size, int) and size > 0),
        key=lambda item: (-item[1], item[0].casefold()),
    )
    total = sum(size for _, size in values)
    if not total:
        raise RuntimeError("GitHub reported no source-language bytes")

    cx, cy, radius = 145, 150, 104
    angle = -90.0
    paths = []
    legend = []
    for index, (language, size) in enumerate(values):
        share = size / total
        end = angle + share * 360
        color = GRAPH_COLORS[index % len(GRAPH_COLORS)]
        if share >= 0.999999:
            path = f'<circle cx="{cx}" cy="{cy}" r="{radius}" fill="{color}"/>'
        else:
            import math
            x1 = cx + radius * math.cos(math.radians(angle))
            y1 = cy + radius * math.sin(math.radians(angle))
            x2 = cx + radius * math.cos(math.radians(end))
            y2 = cy + radius * math.sin(math.radians(end))
            large = 1 if share > 0.5 else 0
            path = f'<path d="M {cx} {cy} L {x1:.2f} {y1:.2f} A {radius} {radius} 0 {large} 1 {x2:.2f} {y2:.2f} Z" fill="{color}" stroke="#0b1220" stroke-width="2"/>'
        paths.append(path)
        y = 78 + index * 36
        legend.append(f'<circle cx="300" cy="{y}" r="6" fill="{color}"/><text x="316" y="{y+5}" fill="#e2e8f0" font-family="Arial,sans-serif" font-size="15">{html.escape(language)}  {share*100:.1f}%</text>')
        angle = end
    return '\n'.join([
        '<svg xmlns="http://www.w3.org/2000/svg" width="560" height="300" viewBox="0 0 560 300" role="img" aria-labelledby="title desc">',
        '<title id="title">Repository source-language share</title>',
        '<desc id="desc">Pie chart of source bytes by programming language.</desc>',
        '<rect width="560" height="300" rx="18" fill="#0b1220"/>',
        '<text x="28" y="34" fill="#f8fafc" font-family="Arial,sans-serif" font-size="18" font-weight="700">Repository language share</text>',
        *paths, *legend, '</svg>',
    ])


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


def update_svg(language_bytes: dict[str, int]) -> None:
    path = Path(__file__).resolve().parents[1] / "assets" / "language-share.svg"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(render_language_svg(language_bytes), encoding="utf-8", newline="")


if __name__ == "__main__":
    stats = fetch_language_bytes()
    update_readme(render_language_graph(stats))
    update_svg(stats)
