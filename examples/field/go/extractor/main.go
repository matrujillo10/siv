// Read SIV's per-file request and emit a fact for every direct Go import.
package main

import (
	"encoding/json"
	"fmt"
	"go/parser"
	"go/token"
	"log"
	"os"
	"path/filepath"
	"strconv"
)

func main() {
	log.SetFlags(0)
	var request struct {
		Root    string `json:"project_root"`
		Targets []struct{ Files []string }
	}
	if err := json.NewDecoder(os.Stdin).Decode(&request); err != nil {
		log.Fatal(err)
	}
	out := json.NewEncoder(os.Stdout)
	for _, target := range request.Targets {
		for _, source := range target.Files {
			emit(out, request.Root, source)
		}
	}
}

func emit(out *json.Encoder, root, source string) {
	rel, err := filepath.Rel(root, source)
	if err != nil {
		log.Fatal(err)
	}
	name := filepath.ToSlash(rel)
	positions := token.NewFileSet()
	file, err := parser.ParseFile(positions, source, nil, parser.SkipObjectResolution)
	if err != nil {
		log.Fatal(err)
	}
	occurrences := make(map[string]int)
	for _, spec := range file.Imports {
		path, err := strconv.Unquote(spec.Path.Value)
		if err != nil {
			log.Fatal(err)
		}
		occurrences[path]++
		pos := positions.PositionFor(spec.Path.Pos(), false)
		if err := out.Encode(map[string]any{
			"kind": "entity", "type": "GoSource.ImportSpec",
			"id":          fmt.Sprintf("%s#%s#%d", name, path, occurrences[path]),
			"attrs":       map[string]string{"owner": file.Name.Name, "path": path},
			"source_file": name, "line": pos.Line,
		}); err != nil {
			log.Fatal(err)
		}
	}
}
