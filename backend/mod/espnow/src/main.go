package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"net"
	"os"
	"strconv"
	"time"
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
			reply(w, map[string]any{"status": "ready", "module": "espnow"})
		case "status":
			reply(w, map[string]any{"status": "ready", "bridge": "ESP32", "configured": os.Getenv("MFEP_ESP32_HOST") != ""})
		case "send":
			send(w, q)
		default:
			reply(w, map[string]any{"error": "commands: status, send"})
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
func send(w *bufio.Writer, q map[string]any) {
	peer, _ := q["peer"].(string)
	m, e := net.ParseMAC(peer)
	if e != nil || len(m) != 6 {
		reply(w, map[string]any{"error": "peer must be a six-byte MAC"})
		return
	}
	host := os.Getenv("KERNEL_TCP_HOST")
	if host == "" {
		host = "127.0.0.1"
	}
	p, _ := strconv.Atoi(os.Getenv("KERNEL_TCP_PORT"))
	if p < 1 || p > 65535 {
		p = 19090
	}
	c, e := net.DialTimeout("tcp", net.JoinHostPort(host, strconv.Itoa(p)), 2*time.Second)
	if e != nil {
		reply(w, map[string]any{"error": "kernel connection failed: " + e.Error()})
		return
	}
	defer c.Close()
	c.SetDeadline(time.Now().Add(3 * time.Second))
	q2 := map[string]any{"action": "packet_manager", "payload": map[string]any{"cmd": "send", "transport": "espnow", "peer": m.String(), "packet": q["packet"]}}
	if e = json.NewEncoder(c).Encode(q2); e != nil {
		reply(w, map[string]any{"error": e.Error()})
		return
	}
	var result any
	if e = json.NewDecoder(bufio.NewReader(c)).Decode(&result); e != nil {
		reply(w, map[string]any{"error": "kernel response failed: " + e.Error()})
		return
	}
	reply(w, result)
}
