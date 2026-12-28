// The Go side of the comparison with Tondo: each benchmark does the same
// work as the Tondo benchmark of the same name in ../tondo, and `b.Loop`
// keeps the compiler from dropping it, as `testing.bench` does.
package bench

import (
	"context"
	"encoding/json"
	"fmt"
	"math"
	"os/exec"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"testing"
)

// What the benchmarks give, kept so that the compiler keeps the work; of
// their own types, so that keeping them allocates nothing.
var (
	sinkInt    int
	sinkFloat  float64
	sinkBool   bool
	sinkString string
	sinkInts   []int
	sinkFloats []float64
	sinkAny    any
	sinkItem   item
)

func fib(n int) int {
	if n < 2 {
		return n
	}
	return fib(n-1) + fib(n-2)
}

func apply(f func(int) int, times int) int {
	total := 0
	for i := 0; i < times; i++ {
		total += f(i)
	}
	return total
}

func BenchmarkCalls(b *testing.B) {
	b.Run("fib 25", func(b *testing.B) {
		for b.Loop() {
			sinkInt = fib(25)
		}
	})
	step := 3
	b.Run("closure 1000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = apply(func(x int) int { return x + step }, 1000)
		}
	})
}

type request struct {
	id    int
	user  int
	path  string
	tries int
}

type requestKey struct{}

func weigh(ctx context.Context) int {
	r := ctx.Value(requestKey{}).(*request)
	return r.id + r.user
}

func given(ctx context.Context, times int) int {
	total := 0
	for i := 0; i < times; i++ {
		r := *ctx.Value(requestKey{}).(*request)
		r.id = i
		total += weigh(context.WithValue(ctx, requestKey{}, &r))
	}
	return total
}

func BenchmarkContexts(b *testing.B) {
	ctx := context.WithValue(context.Background(), requestKey{}, &request{user: 1, path: "/", tries: 3})
	b.Run("with 1000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = given(ctx, 1000)
		}
	})
}

func sum(count int) int {
	total := 0
	for i := 0; i < count; i++ {
		total += i * i % 7
	}
	return total
}

func collatz(limit int) int {
	steps := 0
	for start := 1; start < limit; start++ {
		n := start
		for n != 1 {
			if n%2 == 0 {
				n = n / 2
			} else {
				n = 3*n + 1
			}
			steps++
		}
	}
	return steps
}

func BenchmarkLoops(b *testing.B) {
	b.Run("sum 1000000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = sum(1_000_000)
		}
	})
	b.Run("collatz 10000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = collatz(10_000)
		}
	})
}

func mandelbrot(size int) int {
	inside := 0
	for row := 0; row < size; row++ {
		for column := 0; column < size; column++ {
			cr := float64(column)*3.0/float64(size) - 2.0
			ci := float64(row)*2.0/float64(size) - 1.0
			zr, zi := 0.0, 0.0
			iteration := 0
			for iteration < 50 && zr*zr+zi*zi <= 4.0 {
				next := zr*zr - zi*zi + cr
				zi = 2.0*zr*zi + ci
				zr = next
				iteration++
			}
			if iteration == 50 {
				inside++
			}
		}
	}
	return inside
}

func roots(count int) float64 {
	total := 0.0
	for i := 0; i < count; i++ {
		total += math.Sqrt(float64(i))
	}
	return total
}

func BenchmarkFloats(b *testing.B) {
	b.Run("mandelbrot 64", func(b *testing.B) {
		for b.Loop() {
			sinkInt = mandelbrot(64)
		}
	})
	b.Run("sqrt 100000", func(b *testing.B) {
		for b.Loop() {
			sinkFloat = roots(100_000)
		}
	})
	values, others := floatsOf(100_000), floatsOf(100_000)
	slices.Reverse(others)
	b.Run("sum 100000", func(b *testing.B) {
		for b.Loop() {
			total := 0.0
			for _, value := range values {
				total += value
			}
			sinkFloat = total
		}
	})
	b.Run("dot 100000", func(b *testing.B) {
		for b.Loop() {
			total := 0.0
			for i, value := range values {
				total += value * others[i]
			}
			sinkFloat = total
		}
	})
	b.Run("add 100000", func(b *testing.B) {
		for b.Loop() {
			sum := make([]float64, len(values))
			for i, value := range values {
				sum[i] = value + others[i]
			}
			sinkFloats = sum
		}
	})
}

func floatsOf(count int) []float64 {
	values := make([]float64, count)
	for i := range values {
		values[i] = float64(i%97) * 0.5
	}
	return values
}

func joined(count int) string {
	var builder strings.Builder
	for i := 0; i < count; i++ {
		builder.WriteString("part")
		builder.WriteString(strconv.Itoa(i))
	}
	return builder.String()
}

func ints(count int) int {
	total := 0
	for i := 0; i < count; i++ {
		total += len(strconv.Itoa(i))
	}
	return total
}

func BenchmarkTensors(b *testing.B) {
	square, other := floatsOf(64*64), floatsOf(64*64)
	slices.Reverse(other)
	b.Run("matmul 64", func(b *testing.B) {
		for b.Loop() {
			product := make([]float64, 64*64)
			for i := 0; i < 64; i++ {
				for j := 0; j < 64; j++ {
					total := 0.0
					for k := 0; k < 64; k++ {
						total += square[i*64+k] * other[k*64+j]
					}
					product[i*64+j] = total
				}
			}
			sinkFloats = product
		}
	})
	wide, row := floatsOf(256*256), floatsOf(256)
	b.Run("broadcast 256", func(b *testing.B) {
		for b.Loop() {
			sum := make([]float64, len(wide))
			for i := 0; i < 256; i++ {
				for j := 0; j < 256; j++ {
					sum[i*256+j] = wide[i*256+j] + row[j]
				}
			}
			sinkFloats = sum
		}
	})
}

func BenchmarkStrings(b *testing.B) {
	name, place := "ada", "london"
	b.Run("interpolate", func(b *testing.B) {
		for b.Loop() {
			sinkString = name + " lives in " + place + ", age " + strconv.Itoa(36)
		}
	})
	b.Run("builder 100", func(b *testing.B) {
		for b.Loop() {
			sinkString = joined(100)
		}
	})
	csv := strings.Join(repeat([]string{"alpha", "beta", "gamma", "delta"}, 25), ",")
	b.Run("split 100", func(b *testing.B) {
		for b.Loop() {
			sinkInt = len(strings.Split(csv, ","))
		}
	})
	b.Run("int to text 1000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = ints(1000)
		}
	})
	haystack := strings.Repeat("abcdefghij", 100) + "needle"
	b.Run("contains 1000", func(b *testing.B) {
		for b.Loop() {
			sinkBool = strings.Contains(haystack, "needle")
		}
	})
}

func repeat(values []string, times int) []string {
	var out []string
	for i := 0; i < times; i++ {
		out = append(out, values...)
	}
	return out
}

// shuffled gives count numbers in a fixed shuffled order, from a linear
// congruential generator, as the Tondo side makes them.
func shuffled(count int) []int {
	var values []int
	seed := 42
	for i := 0; i < count; i++ {
		seed = (seed*1_103_515_245 + 12345) % 2_147_483_648
		values = append(values, seed%100_000)
	}
	return values
}

func pushed(count int) int {
	var values []int
	for i := 0; i < count; i++ {
		values = append(values, i)
	}
	return len(values)
}

func indexed(values []int) int {
	total := 0
	for i := 0; i < len(values); i++ {
		total += values[i]
	}
	return total
}

// totalOf gives the sum of the values, to check a row's answer.
func totalOf(values []int) int {
	total := 0
	for _, x := range values {
		total += x
	}
	return total
}

func BenchmarkArrays(b *testing.B) {
	b.Run("push 1000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = pushed(1000)
		}
	})
	values := shuffled(10_000)
	b.Run("sort 10000", func(b *testing.B) {
		for b.Loop() {
			sorted := append([]int(nil), values...)
			sort.Ints(sorted)
			sinkInts = sorted
		}
	})
	b.Run("map filter sum 10000", func(b *testing.B) {
		for b.Loop() {
			doubled := make([]int, 0, len(values))
			for _, x := range values {
				doubled = append(doubled, x*2)
			}
			var kept []int
			for _, x := range doubled {
				if x%3 == 0 {
					kept = append(kept, x)
				}
			}
			total := 0
			for _, x := range kept {
				total += x
			}
			sinkInt = total
		}
	})
	b.Run("index sum 10000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = indexed(values)
		}
	})
	// A million, past the caches: the sort's copy is one large allocation
	// a run, and the mapped slice one written at memory's speed.
	million := shuffled(1_000_000)
	b.Run("sort 1000000", func(b *testing.B) {
		for b.Loop() {
			sorted := append([]int(nil), million...)
			sort.Ints(sorted)
			sinkInts = sorted
		}
		if len(sinkInts) != 1_000_000 || totalOf(sinkInts) != 49_959_089_856 || sinkInts[0] != 0 ||
			sinkInts[500_000] != 49_958 || sinkInts[999_999] != 99_999 {
			b.Fatalf("sort 1000000 gave %d values summing to %d", len(sinkInts), totalOf(sinkInts))
		}
	})
	b.Run("map 1000000", func(b *testing.B) {
		for b.Loop() {
			mapped := make([]int, len(million))
			for i, x := range million {
				mapped[i] = x*3 + 1
			}
			sinkInts = mapped
		}
		if len(sinkInts) != 1_000_000 || totalOf(sinkInts) != 149_878_269_568 || sinkInts[0] != 288_082 ||
			sinkInts[999_999] != 253_567 {
			b.Fatalf("map 1000000 gave %d values summing to %d", len(sinkInts), totalOf(sinkInts))
		}
	})
}

func inserted(count int) int {
	squares := map[int]int{}
	for i := 0; i < count; i++ {
		squares[i] = i * 2
	}
	return len(squares)
}

func looked(squares map[int]int, count int) int {
	total := 0
	for i := 0; i < count; i++ {
		total += squares[i]
	}
	return total
}

func named(count int) int {
	ages := map[string]int{}
	for i := 0; i < count; i++ {
		ages["key "+strconv.Itoa(i)] = i
	}
	return len(ages)
}

func BenchmarkMaps(b *testing.B) {
	b.Run("insert 10000 ints", func(b *testing.B) {
		for b.Loop() {
			sinkInt = inserted(10_000)
		}
	})
	squares := map[int]int{}
	for i := 0; i < 10_000; i++ {
		squares[i] = i * 2
	}
	b.Run("lookup 10000 ints", func(b *testing.B) {
		for b.Loop() {
			sinkInt = looked(squares, 10_000)
		}
	})
	b.Run("insert 1000 strings", func(b *testing.B) {
		for b.Loop() {
			sinkInt = named(1000)
		}
	})
	// A million: a map that grows past the caches through its rehashes,
	// and lookups in the generator's order, most of them a miss of them.
	b.Run("insert 1000000 ints", func(b *testing.B) {
		for b.Loop() {
			sinkInt = inserted(1_000_000)
		}
		if sinkInt != 1_000_000 {
			b.Fatalf("insert 1000000 ints gave %d", sinkInt)
		}
	})
	million := map[int]int{}
	for i := 0; i < 1_000_000; i++ {
		million[i] = i * 2
	}
	keys := scattered(1_000_000)
	b.Run("lookup 1000000 ints", func(b *testing.B) {
		for b.Loop() {
			sinkInt = lookedUp(million, keys)
		}
		if sinkInt != 1_000_787_979_712 || keys[0] != 496_027 {
			b.Fatalf("lookup 1000000 ints gave %d", sinkInt)
		}
	})
}

// scattered gives count keys below count in the generator's order, as the
// Tondo side makes them.
func scattered(count int) []int {
	keys := make([]int, 0, count)
	seed := 42
	for i := 0; i < count; i++ {
		seed = (seed*1_103_515_245 + 12345) % 2_147_483_648
		keys = append(keys, seed%count)
	}
	return keys
}

func lookedUp(squares map[int]int, keys []int) int {
	total := 0
	for _, key := range keys {
		total += squares[key]
	}
	return total
}

type point struct{ x, y int }

type user struct {
	name string
	age  int
}

func points(count int) int {
	var all []point
	for i := 0; i < count; i++ {
		all = append(all, point{x: i, y: i * 2})
	}
	total := 0
	for _, p := range all {
		total += p.x + p.y
	}
	return total
}

func users(count int) int {
	var all []user
	for i := 0; i < count; i++ {
		all = append(all, user{name: "user " + strconv.Itoa(i), age: i % 90})
	}
	return len(all)
}

func BenchmarkStructs(b *testing.B) {
	b.Run("points 1000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = points(1000)
		}
	})
	b.Run("users 1000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = users(1000)
		}
	})
}

type item struct {
	ID        int      `json:"id"`
	Name      string   `json:"name"`
	Price     float64  `json:"price"`
	Tags      []string `json:"tags"`
	Available bool     `json:"available"`
}

const document = `{"id": 7, "name": "lamp", "price": 19.5, "tags": ["home", "light"], "available": true, "stock": 120, "color": "white", "weight": 1.25, "brand": "lumen", "code": "LMP-7"}`

func numbers(count int) string {
	parts := make([]string, 0, count)
	for i := 0; i < count; i++ {
		parts = append(parts, strconv.Itoa(i))
	}
	return "[" + strings.Join(parts, ",") + "]"
}

func BenchmarkJson(b *testing.B) {
	b.Run("parse object", func(b *testing.B) {
		for b.Loop() {
			var value any
			if err := json.Unmarshal([]byte(document), &value); err != nil {
				b.Fatal(err)
			}
			sinkAny = value
		}
	})
	array := numbers(1000)
	b.Run("parse 1000 numbers", func(b *testing.B) {
		for b.Loop() {
			var value any
			if err := json.Unmarshal([]byte(array), &value); err != nil {
				b.Fatal(err)
			}
			sinkAny = value
		}
	})
	b.Run("decode struct", func(b *testing.B) {
		for b.Loop() {
			var value item
			if err := json.Unmarshal([]byte(document), &value); err != nil {
				b.Fatal(err)
			}
			sinkItem = value
		}
	})
	var items []item
	for i := 0; i < 100; i++ {
		items = append(items, item{ID: i, Name: fmt.Sprintf("item %d", i), Price: float64(i) * 1.5, Tags: []string{"a", "b"}, Available: i%2 == 0})
	}
	b.Run("encode 100 structs", func(b *testing.B) {
		for b.Loop() {
			text, err := json.Marshal(items)
			if err != nil {
				b.Fatal(err)
			}
			sinkString = string(text)
		}
	})
	// A mebibyte of 12,548 sales, decoded into records and written again,
	// the same bytes as Tondo's; the written bytes are kept as they are.
	written, err := json.Marshal(sales(12_548))
	if err != nil || len(written) != 1_048_559 || fnv64a(string(written)) != 17440677758073632460 {
		b.Fatalf("the sales are not the mebibyte Tondo writes: %d bytes, %v", len(written), err)
	}
	var decoded []sale
	b.Run("decode 1MiB", func(b *testing.B) {
		for b.Loop() {
			decoded = nil
			if err := json.Unmarshal(written, &decoded); err != nil {
				b.Fatal(err)
			}
			sinkAny = decoded
		}
		cents := 0
		for _, s := range decoded {
			cents += s.Cents
		}
		last := decoded[len(decoded)-1]
		if len(decoded) != 12_548 || cents != 623_750_426 || last.Region != "east" || !slices.Equal(last.Items, []string{"a2", "b2", "c2"}) {
			b.Fatalf("decode 1MiB gave %d sales of %d cents", len(decoded), cents)
		}
	})
	b.Run("encode 1MiB", func(b *testing.B) {
		var text []byte
		for b.Loop() {
			text, err = json.Marshal(decoded)
			if err != nil {
				b.Fatal(err)
			}
			sinkAny = text
		}
		if string(text) != string(written) {
			b.Fatalf("encode 1MiB gave %d bytes", len(text))
		}
	})
}

type sale struct {
	ID       int      `json:"id"`
	Customer int      `json:"customer"`
	Cents    int      `json:"cents"`
	Region   string   `json:"region"`
	Items    []string `json:"items"`
}

// sales gives count sales from the generator, each with three items, as the
// Tondo side makes them.
func sales(count int) []sale {
	regions := []string{"north", "south", "east", "west"}
	all := make([]sale, 0, count)
	seed := 42
	for id := 0; id < count; id++ {
		seed = (seed*1_103_515_245 + 12345) % 2_147_483_648
		all = append(all, sale{
			ID:       id,
			Customer: seed % 1000,
			Cents:    seed % 100_000,
			Region:   regions[seed%4],
			Items:    []string{fmt.Sprintf("a%d", seed%10), fmt.Sprintf("b%d", seed%20), fmt.Sprintf("c%d", seed%30)},
		})
	}
	return all
}

func BenchmarkRegex(b *testing.B) {
	pattern := regexp.MustCompile(`^[a-z]+\.[a-z]+@[a-z]+\.com$`)
	lines := make([]string, 0, 1000)
	for i := 0; i < 1000; i++ {
		if i%2 == 0 {
			lines = append(lines, "ada.lovelace@example.com")
		} else {
			lines = append(lines, "not an address "+strconv.Itoa(i))
		}
	}
	b.Run("match 1000", func(b *testing.B) {
		for b.Loop() {
			found := 0
			for _, line := range lines {
				if pattern.MatchString(line) {
					found++
				}
			}
			sinkInt = found
		}
	})
	// A mebibyte of text in other scripts with an address every hundredth
	// line: the search for the pattern's literal, and the matches made.
	others := strings.Repeat(strings.TrimSpace(otherWords)+"\n", 99)
	text := strings.Repeat(others+"write to ada.lovelace@example.com today\n", 150)
	finder := regexp.MustCompile(`[a-z]+\.[a-z]+@[a-z]+\.com`)
	b.Run("findAll 1MiB", func(b *testing.B) {
		var found [][]int
		for b.Loop() {
			found = finder.FindAllStringIndex(text, -1)
			sinkAny = found
		}
		length := 0
		for _, span := range found {
			length += span[1] - span[0]
		}
		if len(found) != 150 || length != 3600 || len(text) != 1_030_650 {
			b.Fatalf("findAll 1MiB found %d addresses of %d bytes", len(found), length)
		}
	})
}

func spawned(count int) int {
	results := make([]int, count)
	var group sync.WaitGroup
	for i := 0; i < count; i++ {
		group.Add(1)
		go func(i int) {
			defer group.Done()
			results[i] = i * i
		}(i)
	}
	group.Wait()
	total := 0
	for _, r := range results {
		total += r
	}
	return total
}

func piped(count int) int {
	values := make(chan int, 64)
	go func() {
		for i := 0; i < count; i++ {
			values <- i
		}
		close(values)
	}()
	total := 0
	for value := range values {
		total += value
	}
	return total
}

func BenchmarkTasks(b *testing.B) {
	b.Run("spawn 1000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = spawned(1000)
		}
	})
	b.Run("channel 10000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = piped(10_000)
		}
	})
}

func nine() int {
	return 9
}

// A goroutine started and waited for, as a task and its `Join`.
func joinedOne() int {
	result := make(chan int, 1)
	go func() { result <- nine() }()
	return <-result
}

// Goroutines that take one lock in turn.
func contended(tasks, times int) int {
	var lock sync.Mutex
	var group sync.WaitGroup
	count := 0
	for t := 0; t < tasks; t++ {
		group.Add(1)
		go func() {
			defer group.Done()
			for i := 0; i < times; i++ {
				lock.Lock()
				count++
				lock.Unlock()
			}
		}()
	}
	group.Wait()
	return count
}

func feed(out chan<- int, count int) {
	for i := 0; i < count; i++ {
		out <- i
	}
}

// What two producers send, taken by `select` as it comes.
func selected(count int) int {
	first, second := make(chan int, 16), make(chan int, 16)
	go feed(first, count)
	go feed(second, count)
	total, received := 0, 0
	for received < 2*count {
		select {
		case value := <-first:
			total += value
		case value := <-second:
			total += value
		}
		received++
	}
	return total
}

func BenchmarkRuntime(b *testing.B) {
	b.Run("join 1", func(b *testing.B) {
		for b.Loop() {
			sinkInt = joinedOne()
		}
	})
	b.Run("mutex 4x1000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = contended(4, 1000)
		}
	})
	b.Run("select 1000", func(b *testing.B) {
		for b.Loop() {
			sinkInt = selected(1000)
		}
	})
}

// A program started and waited for, by its name, looked up on PATH, and by
// its path.
func BenchmarkProcesses(b *testing.B) {
	b.Run("true by name", func(b *testing.B) {
		for b.Loop() {
			if err := exec.Command("true").Run(); err != nil {
				b.Fatal(err)
			}
		}
	})
	// Its path as this system has it: /usr/bin/true, or /bin/true on Alpine.
	path, err := exec.LookPath("true")
	if err != nil {
		b.Fatal(err)
	}
	b.Run("true by path", func(b *testing.B) {
		for b.Loop() {
			if err := exec.Command(path).Run(); err != nil {
				b.Fatal(err)
			}
		}
	})
}
