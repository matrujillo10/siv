package store

import "example.com/ledger/ledger"

func (m *Memory) Entries(account string) []ledger.Entry {
	m.mu.Lock()
	defer m.mu.Unlock()
	var out []ledger.Entry
	for _, e := range m.entries {
		if e.Account == account {
			out = append(out, e)
		}
	}
	return out
}
