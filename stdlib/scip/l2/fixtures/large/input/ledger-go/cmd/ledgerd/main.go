package main

import (
	"fmt"

	"example.com/ledger/ledger"
	"example.com/ledger/store"
)

func main() {
	s := store.NewMemory()
	_ = ledger.Post(s, ledger.Entry{Account: "cash", Cents: 500})
	fmt.Println(ledger.Balance(s, "cash"))
}
