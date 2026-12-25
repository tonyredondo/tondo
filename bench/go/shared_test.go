// The collections goroutines share: sync.Map, and for a queue and a stack,
// which Go's library lacks, the mutex over a slice that programs write.
package bench

import (
	"sync"
	"testing"
)

type guarded struct {
	mutex sync.Mutex
	items []int
}

func (g *guarded) push(value int) {
	g.mutex.Lock()
	defer g.mutex.Unlock()
	g.items = append(g.items, value)
}

func (g *guarded) popFront() (int, bool) {
	g.mutex.Lock()
	defer g.mutex.Unlock()
	if len(g.items) == 0 {
		return 0, false
	}
	value := g.items[0]
	g.items = g.items[1:]
	return value, true
}

func (g *guarded) pop() (int, bool) {
	g.mutex.Lock()
	defer g.mutex.Unlock()
	last := len(g.items) - 1
	if last < 0 {
		return 0, false
	}
	value := g.items[last]
	g.items = g.items[:last]
	return value, true
}

func mapRounds(shared *sync.Map, count int) int {
	total := 0
	for i := 0; i < count; i++ {
		shared.Swap(i%16, i)
		if value, ok := shared.LoadAndDelete(i % 16); ok {
			total += value.(int)
		}
	}
	return total
}

func queueRounds(queue *guarded, count int) int {
	total := 0
	for i := 0; i < count; i++ {
		queue.push(i)
		if value, ok := queue.popFront(); ok {
			total += value
		}
	}
	return total
}

func stackRounds(stack *guarded, count int) int {
	total := 0
	for i := 0; i < count; i++ {
		stack.push(i)
		if value, ok := stack.pop(); ok {
			total += value
		}
	}
	return total
}

func BenchmarkShared(b *testing.B) {
	kept := func(b *testing.B) {
		if sinkInt != 499_500 {
			b.Fatalf("the values taken out sum to %d", sinkInt)
		}
	}
	b.Run("map insert remove 1000", func(b *testing.B) {
		var shared sync.Map
		for b.Loop() {
			sinkInt = mapRounds(&shared, 1000)
		}
		kept(b)
	})
	b.Run("queue push pop 1000", func(b *testing.B) {
		var queue guarded
		for b.Loop() {
			sinkInt = queueRounds(&queue, 1000)
		}
		kept(b)
	})
	b.Run("stack push pop 1000", func(b *testing.B) {
		var stack guarded
		for b.Loop() {
			sinkInt = stackRounds(&stack, 1000)
		}
		kept(b)
	})
}
