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

const limit = 1400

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
			reply(w, map[string]any{"status": "ready", "module": "packet_manager"})
		case "status":
			reply(w, map[string]any{"status": "ready", "max_packet_bytes": limit, "esp32_configured": os.Getenv("MFEP_ESP32_HOST") != ""})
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
	transport, _ := q["transport"].(string)
	if transport != "wifi" && transport != "espnow" {
		reply(w, map[string]any{"error": "transport must be wifi or espnow"})
		return
	}
	var peer any
	if transport == "espnow" {
		p, _ := q["peer"].(string)
		m, e := net.ParseMAC(p)
		if e != nil || len(m) != 6 {
			reply(w, map[string]any{"error": "ESP-NOW needs a six-byte peer MAC"})
			return
		}
		peer = m.String()
	}
	host := os.Getenv("MFEP_ESP32_HOST")
	if host == "" {
		reply(w, map[string]any{"error": "MFEP_ESP32_HOST is not configured"})
		return
	}
	port := 19092
	if p := os.Getenv("MFEP_ESP32_PORT"); p != "" {
		n, e := strconv.Atoi(p)
		if e != nil || n < 1 || n > 65535 {
			reply(w, map[string]any{"error": "MFEP_ESP32_PORT must be 1..65535"})
			return
		}
		port = n
	}
	packet, ok := q["packet"]
	if !ok {
		reply(w, map[string]any{"error": "packet is required"})
		return
	}
	data, e := json.Marshal(map[string]any{"protocol": "mfep.v1", "transport": transport, "peer": peer, "packet": packet})
	if e != nil || len(data) > limit {
		reply(w, map[string]any{"error": "packet invalid or exceeds 1400-byte UDP limit"})
		return
	}
	addr, e := net.ResolveUDPAddr("udp", net.JoinHostPort(host, strconv.Itoa(port)))
	if e != nil {
		reply(w, map[string]any{"error": "invalid ESP32 address: " + e.Error()})
		return
	}
	c, e := net.DialUDP("udp", nil, addr)
	if e != nil {
		reply(w, map[string]any{"error": e.Error()})
		return
	}
	defer c.Close()
	c.SetWriteDeadline(time.Now().Add(500 * time.Millisecond))
	n, e := c.Write(data)
	if e != nil {
		reply(w, map[string]any{"error": e.Error()})
		return
	}
	reply(w, map[string]any{"status": "datagram_sent", "delivery_confirmed": false, "bytes": n, "transport": transport, "endpoint": addr.String()})
}
