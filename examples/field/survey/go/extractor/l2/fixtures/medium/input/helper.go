package queue

import unit "testing"

type suite struct{}

//line ignored.go:900
func Test(unitT *unit.T)         {}
func Testé(*unit.T)              {}
func (suite) TestMethod(*unit.T) {}
func TestGeneric[V any](*unit.T) {}
func TestGroup(a, b *unit.T)     {}
func TestValue(*unit.T) int      { return 1 }
func TestWrong(*unit.B)          {}
func TestWithTB(unit.TB)         {}
