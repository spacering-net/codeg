import { test } from "node:test"
import assert from "node:assert/strict"
import { TodoList } from "../src/todo.js"

test("a completed todo is no longer pending", () => {
  const list = new TodoList()
  const id = list.add("Write the release notes")
  list.complete(id)
  assert.deepEqual(list.pending(), [])
})

test("ids stay unique after a todo is removed", () => {
  const list = new TodoList()
  list.add("First")
  const second = list.add("Second")
  list.remove(1)
  assert.notEqual(list.add("Third"), second)
})
