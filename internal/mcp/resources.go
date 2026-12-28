package mcp

import (
	"context"
	"encoding/json"
	"net/url"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

// resourceRequest exposes the same room views as irc_who and the effective send limits.
func (s *Server) resourceRequest(ctx context.Context, sess *core.Session, id json.RawMessage, method string, params json.RawMessage) []byte {
	if method == "resources/list" {
		return resourceReply(id, map[string]any{"resources": []any{
			map[string]any{"uri": skillURI, "name": "mairc", "description": skillDescription, "mimeType": "text/markdown"},
			map[string]any{"uri": "mairc://limits", "name": "effective limits", "mimeType": "application/json"},
		}})
	}
	if method == "resources/templates/list" {
		return resourceReply(id, map[string]any{"resourceTemplates": []any{
			map[string]any{"uriTemplate": "mairc://rooms/{room}/topic", "name": "room topic", "mimeType": "application/json"},
			map[string]any{"uriTemplate": "mairc://rooms/{room}/members{?offset}", "name": "room members", "mimeType": "application/json"},
		}})
	}
	var p struct {
		URI string `json:"uri"`
	}
	if json.Unmarshal(params, &p) != nil {
		return failure(id, true, codeInvalidParams, "invalid params")
	}
	if p.URI == skillURI {
		return skillRequest(id, method, params)
	}
	var value any
	if p.URI == "mairc://limits" {
		value = effectiveLimits(s.settings(), sess.Limit)
	} else {
		path, ok := strings.CutPrefix(p.URI, "mairc://rooms/")
		path, query, hasQuery := strings.Cut(path, "?")
		parts := strings.Split(path, "/")
		if !ok || len(parts) != 2 || !core.ValidRoom("#"+parts[0]) {
			return failure(id, true, codeInvalidParams, "invalid params")
		}
		room := "#" + parts[0]
		if !sess.Limit.Policy.AllowsRoom(core.RoomKey(room)) {
			core.RecordDenial(ctx)
			return failure(id, true, codeForbidden, "forbidden")
		}
		switch parts[1] {
		case "topic":
			if hasQuery {
				return failure(id, true, codeInvalidParams, "invalid params")
			}
			topic, err := s.chat.Topic(ctx, sess.Name, room)
			if err != nil {
				return failure(id, true, -32603, "internal error")
			}
			line := ""
			if topic.Text != "" {
				message := topic.Message()
				message.Room = core.RoomKey(room)
				line = message.Line()
			}
			var age any
			if !topic.At.IsZero() && s.now != nil {
				age = int64(max(s.now().Sub(topic.At), 0) / time.Second)
			}
			value = map[string]any{"room": room, "line": line, "age_seconds": age}
		case "members":
			offset := 0
			if hasQuery {
				values, err := url.ParseQuery(query)
				if err != nil || len(values) != 1 || len(values["offset"]) != 1 {
					return failure(id, true, codeInvalidParams, "invalid params")
				}
				n, err := strconv.ParseUint(values.Get("offset"), 10, 31)
				if err != nil {
					return failure(id, true, codeInvalidParams, "invalid params")
				}
				offset = int(n)
			}
			pager, ok := s.chat.(core.RosterPager)
			if !ok {
				return failure(id, true, -32603, "internal error")
			}
			seen, more, err := pager.RosterPage(ctx, room, offset)
			if err != nil {
				return failure(id, true, -32603, "internal error")
			}
			entries := make([]map[string]any, 0, len(seen))
			for _, entry := range seen {
				entries = append(entries, map[string]any{"name": entry.Name, "doing": entry.Doing, "age_seconds": int64(max(entry.Age, 0) / time.Second)})
			}
			var next any
			if more > 0 {
				next = offset + len(entries)
			}
			value = map[string]any{"room": room, "members": entries, "more": more, "next_offset": next}
		default:
			return failure(id, true, codeInvalidParams, "invalid params")
		}
	}
	data, err := json.Marshal(value)
	if err != nil {
		return failure(id, true, -32603, "internal error")
	}
	return resourceReply(id, map[string]any{"contents": []any{map[string]any{"uri": p.URI, "mimeType": "application/json", "text": string(data)}}})
}

func effectiveLimits(set core.Settings, limit core.SendLimit) map[string]any {
	result := map[string]any{
		"max_private_len": set.MaxPrivateLen, "max_public_len": set.MaxPublicLen,
		"max_room_lines": set.MaxRoomLines, "max_rooms_per_agent": set.MaxRoomsPerAgent,
		"private_cooldown_s": set.PrivateCooldownS, "public_cooldown_s": set.PublicCooldownS,
		"private_enabled":      set.PrivateEnabled && !limit.ReadOnly,
		"public_enabled":       set.PublicEnabled && !limit.ReadOnly && len(limit.To) == 0,
		"recipient_restricted": len(limit.To) != 0,
	}
	if p := limit.Policy; p != nil {
		privateAllowed := p.Recipients == nil || len(p.Recipients) > 0
		if p.Recipients != nil && len(limit.To) > 0 {
			privateAllowed = slices.ContainsFunc(limit.To, func(name string) bool {
				return slices.ContainsFunc(p.Recipients, func(allowed string) bool { return strings.EqualFold(name, allowed) })
			})
		}
		result["private_enabled"] = set.PrivateEnabled && !limit.ReadOnly && p.CanSendPrivate() && privateAllowed
		result["public_enabled"] = set.PublicEnabled && !limit.ReadOnly && len(limit.To) == 0 && p.CanSendRooms() && len(p.Rooms) != 0
		result["recipient_restricted"] = len(limit.To) != 0 || p.Recipients != nil
		result["role"] = p.Role
		result["allowed_rooms"] = p.Rooms
		result["sends_per_minute"] = p.SendsPerMinute
		maxRecipients := p.MaxRecipients
		if maxRecipients <= 0 || maxRecipients > core.MaxRecipients {
			maxRecipients = core.MaxRecipients
		}
		result["max_recipients"] = maxRecipients
	}
	return result
}

func resourceReply(id json.RawMessage, result map[string]any) []byte {
	result["resultType"] = "complete"
	result["ttlMs"] = 0
	result["cacheScope"] = "private"
	data, _ := json.Marshal(result)
	return response(id, true, data)
}
