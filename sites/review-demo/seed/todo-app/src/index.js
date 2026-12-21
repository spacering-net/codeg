import { existsSync, readFileSync, writeFileSync } from "node:fs"
import { TodoList } from "./todo.js"

const FILE = new URL("../todos.json", import.meta.url)
const list = new TodoList(
  existsSync(FILE) ? JSON.parse(readFileSync(FILE, "utf8")) : []
)

const [command, ...args] = process.argv.slice(2)
switch (command) {
  case "add":
    console.log(`Added #${list.add(args.join(" "))}`)
    break
  case "done":
    list.complete(Number(args[0]))
    break
  case "remove":
    list.remove(Number(args[0]))
    break
  default:
    for (const todo of list.items) {
      console.log(`${todo.done ? "x" : " "} #${todo.id} ${todo.title}`)
    }
}
writeFileSync(FILE, JSON.stringify(list.items, null, 2))
