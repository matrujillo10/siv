// Project only the exported *Router signatures in one router.go per snapshot.
package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"go/ast"
	"go/parser"
	"go/printer"
	"go/token"
	"log"
	"os"
	"strings"
)

type Target struct {
	Files    []string
	Previous *Target
}

// Expand grouped parameters and ignore their local names.
func fields(fs *token.FileSet, list *ast.FieldList) []string {
	var result []string
	if list != nil {
		for _, f := range list.List {
			var b bytes.Buffer
			if err := printer.Fprint(&b, fs, f.Type); err != nil {
				log.Fatal(err)
			}
			result = append(result, b.String())
			for i := 1; i < len(f.Names); i++ {
				result = append(result, b.String())
			}
		}
	}
	return result
}

func main() {
	var req struct{ Targets []Target }
	if err := json.NewDecoder(os.Stdin).Decode(&req); err != nil {
		log.Fatal(err)
	}
	if len(req.Targets) != 1 || req.Targets[0].Previous == nil {
		log.Fatal("need both snapshots")
	}
	now := req.Targets[0]
	old := *now.Previous
	signatures := map[string]string{}
	enc := json.NewEncoder(os.Stdout)
	for _, side := range []string{"previous", "current"} {
		t := old
		if side == "current" {
			t = now
		}
		if len(t.Files) > 1 {
			log.Fatal("expected at most one router.go per snapshot")
		}
		for _, file := range t.Files {
			fs := token.NewFileSet()
			parsed, err := parser.ParseFile(fs, file, nil, parser.SkipObjectResolution)
			if err != nil {
				log.Fatal(err)
			}
			for _, d := range parsed.Decls {
				fn, ok := d.(*ast.FuncDecl)
				if !ok || fn.Recv == nil || !fn.Name.IsExported() {
					continue
				}
				recv := fields(fs, fn.Recv)
				if len(recv) != 1 || recv[0] != "*Router" {
					continue
				}
				params, returns := fields(fs, fn.Type.Params), fields(fs, fn.Type.Results)
				sig := fmt.Sprintf("(%s) -> (%s)", strings.Join(params, ","), strings.Join(returns, ","))
				id := "Router." + fn.Name.Name
				fact := map[string]any{
					"kind": "entity", "type": "Source.Method", "id": id,
					"attrs":       map[string]any{"arity": len(params), "signature": sig},
					"source_file": file, "line": fs.PositionFor(fn.Pos(), false).Line,
				}
				out := map[string]any{"snapshot": side, "fact": fact}
				if side == "previous" {
					signatures[id] = sig
				} else if before, ok := signatures[id]; ok {
					out["pair"] = map[string]any{"previous_id": id, "modified": before != sig}
				}
				if err := enc.Encode(out); err != nil {
					log.Fatal(err)
				}
			}
		}
	}
}
