package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
)

func main() {
	s := bufio.NewScanner(os.Stdin)
	s.Buffer(make([]byte, 4096), 1<<20)
	w := bufio.NewWriter(os.Stdout)
	defer w.Flush()
	for s.Scan() {
		var q map[string]any
		if e := json.Unmarshal(s.Bytes(), &q); e != nil {
			reply(w, map[string]any{"error": e.Error()})
			continue
		}
		c, _ := q["cmd"].(string)
		if c == "__shutdown__" {
			return
		}
		switch c {
		case "__health__":
			reply(w, map[string]any{"status": "ready", "module": "cache"})
		case "stats":
			stats(w)
		case "clear":
			clearCache(w)
		default:
			reply(w, map[string]any{"error": "commands: stats, clear"})
		}
	}
}
func reply(w *bufio.Writer, v any) {
	b, e := json.Marshal(v)
	if e != nil {
		fmt.Fprintln(w, `{"error":"encode failed"}`)
	} else {
		fmt.Fprintln(w, string(b))
	}
	w.Flush()
}
func root() string {
	if x := os.Getenv("MFEP_CACHE_DIR"); x != "" {
		return x
	}
	return "backend/cache"
}
func stats(w *bufio.Writer) {
	var f, d, b int64
	e := filepath.WalkDir(root(), func(_ string, x fs.DirEntry, e error) error {
		if e != nil {
			return e
		}
		if x.IsDir() {
			if x.Name() != "." {
				d++
			}
			return nil
		}
		i, e := x.Info()
		if e == nil && i.Mode().IsRegular() {
			f++
			b += i.Size()
		}
		return e
	})
	if os.IsNotExist(e) {
		reply(w, map[string]any{"files": 0, "directories": 0, "bytes": 0})
		return
	}
	if e != nil {
		reply(w, map[string]any{"error": e.Error()})
		return
	}
	reply(w, map[string]any{"files": f, "directories": d, "bytes": b})
}
func clearCache(w *bufio.Writer) {
	a, e := os.ReadDir(root())
	if os.IsNotExist(e) {
		reply(w, map[string]any{"status": "cleared", "entries_removed": 0})
		return
	}
	if e != nil {
		reply(w, map[string]any{"error": e.Error()})
		return
	}
	n := 0
	for _, x := range a {
		if e = os.RemoveAll(filepath.Join(root(), x.Name())); e != nil {
			reply(w, map[string]any{"error": fmt.Sprintf("removed %d entries: %v", n, e)})
			return
		}
		n++
	}
	reply(w, map[string]any{"status": "cleared", "entries_removed": n})
}
