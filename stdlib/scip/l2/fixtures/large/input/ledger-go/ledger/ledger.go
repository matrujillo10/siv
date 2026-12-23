package ledger

import "fmt"

// Entry is one posting in the ledger.
type Entry struct {
	Account string
	Cents   int64
}

// Store persists entries.
type Store interface {
	Append(e Entry) error
	Entries(account string) []Entry
}

// Balance sums the entries of an account.
func Balance(s Store, account string) int64 {
	var sum int64
	for _, e := range s.Entries(account) {
		sum += e.Cents
	}
	return sum
}

// Post validates and appends an entry.
func Post(s Store, e Entry) error {
	if e.Account == "" {
		return fmt.Errorf("empty account")
	}
	return s.Append(e)
}
