from pathlib import Path

root = Path(__file__).resolve().parents[2]
readme = (root / "README.md").read_bytes().decode("utf-8")
for marker in ("<<<<<<<", "=======", ">>>>>>>"):
    if marker in readme:
        raise SystemExit(f"README contains unresolved conflict marker: {marker}")
if readme.count("<!-- LANGUAGE-SHARE:START -->") != 1 or readme.count("<!-- LANGUAGE-SHARE:END -->") != 1:
    raise SystemExit("README language graph markers are missing or duplicated")
section = readme.split("<!-- LANGUAGE-SHARE:START -->", 1)[1].split("<!-- LANGUAGE-SHARE:END -->", 1)[0]
if "```mermaid" not in section or "\npie\n" not in section:
    raise SystemExit("README does not contain its embedded Mermaid pie chart")
if "pie showData" in section:
    raise SystemExit("README pie chart should not expose raw byte values")
if "Language share over time" in section or "language-history.json" in readme:
    raise SystemExit("Removed historical graph is still referenced")
print("README encoding, conflict markers, and embedded graph are valid")
