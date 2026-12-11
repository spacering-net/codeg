// The panel's page: React 19 with Codeg's own components
// (@spacering-net/codeg-extension/ui), so it looks like the rest of Codeg.
// The build bundles this file and the CSS it imports into ui/main.html.
import { useEffect, useState } from "react"
import { createRoot } from "react-dom/client"
import {
  connect,
  type FrameClient,
  type FrameContext,
} from "@spacering-net/codeg-extension/frame"
import {
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Input,
  Label,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@spacering-net/codeg-extension/ui"
import "@spacering-net/codeg-extension/ui/styles.css"
import "./main.css"

function App({ codeg }: { codeg: FrameClient }) {
  const [context, setContext] = useState<FrameContext>(codeg.context)
  const [name, setName] = useState("")
  const [tone, setTone] = useState("plain")
  const [answer, setAnswer] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  // Theme, language, workspace and conversation changes arrive here; the
  // theme itself is already applied to the page.
  useEffect(() => {
    const subscription = codeg.onContext(setContext)
    return () => subscription.dispose()
  }, [codeg])

  async function greet() {
    setBusy(true)
    try {
      const text = await codeg.request<string>("greet", { name })
      setAnswer(tone === "loud" ? text.toUpperCase() : text)
    } catch (error) {
      setAnswer(error instanceof Error ? error.message : String(error))
    } finally {
      setBusy(false)
    }
  }

  return (
    <main className="page">
      <Card>
        <CardHeader>
          <CardTitle>{"{{title}}"}</CardTitle>
          <CardDescription>
            {context.workspace ? context.workspace.name : "No workspace"} ·{" "}
            {context.locale}
          </CardDescription>
        </CardHeader>
        <CardContent className="stack">
          <div className="fields">
            <div className="field">
              <Label htmlFor="name">Name</Label>
              <Input
                id="name"
                value={name}
                onChange={(event) => setName(event.target.value)}
              />
            </div>
            <div className="field">
              <Label htmlFor="tone">Tone</Label>
              <Select value={tone} onValueChange={setTone}>
                <SelectTrigger id="tone">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="plain">Plain</SelectItem>
                  <SelectItem value="loud">Loud</SelectItem>
                </SelectContent>
              </Select>
            </div>
          </div>
          <div className="actions">
            <Button onClick={() => void greet()} disabled={busy}>
              Greet
            </Button>
          </div>
          {answer !== null && <p>{answer}</p>}
        </CardContent>
      </Card>
    </main>
  )
}

async function main(): Promise<void> {
  const codeg = await connect() // applies Codeg's theme, font and zoom to the page
  const root = document.getElementById("root")
  if (root) createRoot(root).render(<App codeg={codeg} />)
}

void main()
