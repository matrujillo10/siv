// Observe Go testing signatures without loading or compiling the source packages.
package main

import (
	"bytes"
	"encoding/json"
	"go/ast"
	"go/parser"
	"go/token"
	"log"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"
)

func main() {
	log.SetFlags(0)
	var req struct {
		Root    string `json:"project_root"`
		Scope   string `json:"cache_scope"`
		Options map[string]any
		Targets []struct{ Files []string }
	}
	if err := json.NewDecoder(os.Stdin).Decode(&req); err != nil {
		log.Fatal(err)
	}
	if !filepath.IsAbs(req.Root) || req.Scope != "per_file" || req.Options == nil {
		log.Fatal("invalid per-file request")
	}
	if len(req.Options) != 0 {
		log.Fatal("go-testing-functions takes no options")
	}
	var files []string
	for _, target := range req.Targets {
		if len(target.Files) != 1 {
			log.Fatal("expected one file per scope")
		}
		files = append(files, target.Files[0])
	}
	sort.Strings(files)

	// Commit output only after every file has parsed successfully.
	var batch bytes.Buffer
	batch.WriteString("{\"kind\":\"header\",\"schema_version\":1}\n")
	out := json.NewEncoder(&batch)
	for _, source := range files {
		rel, err := filepath.Rel(req.Root, source)
		if err != nil || !filepath.IsLocal(rel) {
			log.Fatalf("invalid source path %q", source)
		}
		observe(out, filepath.ToSlash(rel), source)
	}
	if _, err := batch.WriteTo(os.Stdout); err != nil {
		log.Fatal(err)
	}
}

func observe(out *json.Encoder, name, source string) {
	data, err := os.ReadFile(source)
	if err != nil {
		log.Fatal(err)
	}
	positions := token.NewFileSet()
	parse := func(mode parser.Mode) *ast.File {
		file, err := parser.ParseFile(positions, name, data, mode|parser.SkipObjectResolution)
		if err != nil {
			log.Fatalf("error: %v", err)
		}
		return file
	}
	aliases := map[string]bool{}
	for _, spec := range parse(parser.ImportsOnly).Imports {
		path, err := strconv.Unquote(spec.Path.Value)
		if err != nil {
			log.Fatalf("error: %s: %v", positions.PositionFor(spec.Pos(), false), err)
		}
		if path == "testing" {
			if spec.Name == nil {
				aliases[path] = true
			} else if spec.Name.Name != "_" {
				aliases[spec.Name.Name] = true
			}
		}
	}
	if len(aliases) == 0 {
		return
	}
	for _, d := range parse(0).Decls {
		fn, ok := d.(*ast.FuncDecl)
		if !ok || fn.Recv != nil || fn.Name.Name == "_" || fn.Type.TypeParams.NumFields() != 0 ||
			fn.Type.Params.NumFields() != 1 || fn.Type.Results.NumFields() != 0 {
			continue
		}
		param := testingType(fn.Type.Params.List[0].Type, aliases)
		prefix := map[string]string{"T": "Test", "B": "Benchmark", "F": "Fuzz", "M": "TestMain"}[param]
		if prefix == "" {
			continue
		}
		// Go accepts "Test" alone and rejects "Testing" as a test name.
		suffix, matches := strings.CutPrefix(fn.Name.Name, prefix)
		first, _ := utf8.DecodeRuneInString(suffix)
		entry := matches && !unicode.IsLower(first) && (param != "M" || suffix == "")
		if err := out.Encode(map[string]any{
			"kind": "entity", "type": "GoSource.TestingFunction",
			"id":          name + "#" + fn.Name.Name,
			"attrs":       map[string]any{"filename": filepath.Base(name), "entry_name": entry},
			"source_file": name, "line": positions.PositionFor(fn.Name.Pos(), false).Line,
		}); err != nil {
			log.Fatal(err)
		}
	}
}

func testingType(expr ast.Expr, aliases map[string]bool) string {
	ptr, ok := expr.(*ast.StarExpr)
	if !ok {
		return ""
	}
	switch t := ptr.X.(type) {
	case *ast.Ident:
		if aliases["."] {
			return t.Name
		}
	case *ast.SelectorExpr:
		if pkg, ok := t.X.(*ast.Ident); ok && aliases[pkg.Name] {
			return t.Sel.Name
		}
	}
	return ""
}
