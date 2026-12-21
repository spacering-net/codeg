// A todo list kept in memory; index.js loads and saves it.
export class TodoList {
  constructor(items = []) {
    this.items = items
  }

  add(title) {
    const id = this.items.length + 1
    this.items.push({ id, title, done: false })
    return id
  }

  remove(id) {
    this.items = this.items.filter((todo) => todo.id !== id)
  }

  complete(id) {
    const item = this.items.find((todo) => todo.id === id)
    if (!item) throw new Error(`No todo #${id}`)
    item.done = true
  }

  pending() {
    return this.items.filter((todo) => !todo.done)
  }
}
