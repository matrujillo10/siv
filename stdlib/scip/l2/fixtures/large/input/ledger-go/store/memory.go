package store

import (
	"sync"

	"example.com/ledger/ledger"
)

// Memory is an in-memory ledger.Store.
type Memory struct {
	mu      sync.Mutex
	entries []ledger.Entry
}

func NewMemory() *Memory {
	return &Memory{}
}

func (m *Memory) Append(e ledger.Entry) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.entries = append(m.entries, e)
	return nil
}
