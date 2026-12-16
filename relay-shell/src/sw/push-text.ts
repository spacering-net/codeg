/**
 * The words of push notifications, written by the service worker itself.
 *
 * The computer does not know which language a device uses, so a push carries
 * only facts (what happened, the conversation's title and the agent's name
 * unless hidden) and the worker words them in the device's language. These
 * strings live apart from the page's dictionaries: the worker shows only
 * these few, and must not pull the page's whole catalogue into its script.
 */
import type { Locale } from "../i18n/index.ts"

export interface PushTexts {
  /** Title when the push names no conversation. */
  appName: string
  /** `{agent}` is the agent's display name. */
  turnComplete: string
  turnCompleteGeneric: string
  permissionRequest: string
  permissionRequestGeneric: string
  questionRequest: string
  questionRequestGeneric: string
  error: string
  errorGeneric: string
  /** The test push sent from the notification settings. */
  test: string
  /** A push the worker cannot read (another version, damaged). */
  fallback: string
}

export const PUSH_TEXTS: Record<Locale, PushTexts> = {
  en: {
    appName: "Codeg",
    turnComplete: "{agent} has finished responding",
    turnCompleteGeneric: "An agent has finished responding",
    permissionRequest: "{agent} needs your permission",
    permissionRequestGeneric: "An agent needs your permission",
    questionRequest: "{agent} is waiting for your answer",
    questionRequestGeneric: "An agent is waiting for your answer",
    error: "{agent} ran into an error",
    errorGeneric: "An agent ran into an error",
    test: "Push notifications are working",
    fallback: "There is new activity on your computer",
  },
  "zh-CN": {
    appName: "Codeg",
    turnComplete: "{agent} 已完成响应",
    turnCompleteGeneric: "智能体已完成响应",
    permissionRequest: "{agent} 需要你授权",
    permissionRequestGeneric: "智能体需要你授权",
    questionRequest: "{agent} 正在等你回答",
    questionRequestGeneric: "智能体正在等你回答",
    error: "{agent} 遇到错误",
    errorGeneric: "智能体遇到错误",
    test: "推送通知工作正常",
    fallback: "电脑上有新动态",
  },
  "zh-TW": {
    appName: "Codeg",
    turnComplete: "{agent} 已完成回應",
    turnCompleteGeneric: "代理已完成回應",
    permissionRequest: "{agent} 需要你授權",
    permissionRequestGeneric: "代理需要你授權",
    questionRequest: "{agent} 正在等你回答",
    questionRequestGeneric: "代理正在等你回答",
    error: "{agent} 遇到錯誤",
    errorGeneric: "代理遇到錯誤",
    test: "推播通知運作正常",
    fallback: "電腦上有新動態",
  },
  ja: {
    appName: "Codeg",
    turnComplete: "{agent} の応答が完了しました",
    turnCompleteGeneric: "エージェントの応答が完了しました",
    permissionRequest: "{agent} が権限の許可を求めています",
    permissionRequestGeneric: "エージェントが権限の許可を求めています",
    questionRequest: "{agent} が回答を待っています",
    questionRequestGeneric: "エージェントが回答を待っています",
    error: "{agent} でエラーが発生しました",
    errorGeneric: "エージェントでエラーが発生しました",
    test: "プッシュ通知は正常に動作しています",
    fallback: "コンピューターで新しい動きがあります",
  },
  ko: {
    appName: "Codeg",
    turnComplete: "{agent} 응답이 완료되었습니다",
    turnCompleteGeneric: "에이전트 응답이 완료되었습니다",
    permissionRequest: "{agent}이(가) 권한 승인을 기다리고 있습니다",
    permissionRequestGeneric: "에이전트가 권한 승인을 기다리고 있습니다",
    questionRequest: "{agent}이(가) 답변을 기다리고 있습니다",
    questionRequestGeneric: "에이전트가 답변을 기다리고 있습니다",
    error: "{agent}에서 오류가 발생했습니다",
    errorGeneric: "에이전트에서 오류가 발생했습니다",
    test: "푸시 알림이 정상적으로 작동합니다",
    fallback: "컴퓨터에 새로운 활동이 있습니다",
  },
  es: {
    appName: "Codeg",
    turnComplete: "{agent} ha terminado de responder",
    turnCompleteGeneric: "Un agente ha terminado de responder",
    permissionRequest: "{agent} necesita tu permiso",
    permissionRequestGeneric: "Un agente necesita tu permiso",
    questionRequest: "{agent} espera tu respuesta",
    questionRequestGeneric: "Un agente espera tu respuesta",
    error: "{agent} encontró un error",
    errorGeneric: "Un agente encontró un error",
    test: "Las notificaciones push funcionan",
    fallback: "Hay actividad nueva en tu ordenador",
  },
  de: {
    appName: "Codeg",
    turnComplete: "{agent} hat die Antwort abgeschlossen",
    turnCompleteGeneric: "Ein Agent hat die Antwort abgeschlossen",
    permissionRequest: "{agent} benötigt deine Erlaubnis",
    permissionRequestGeneric: "Ein Agent benötigt deine Erlaubnis",
    questionRequest: "{agent} wartet auf deine Antwort",
    questionRequestGeneric: "Ein Agent wartet auf deine Antwort",
    error: "{agent} ist auf einen Fehler gestoßen",
    errorGeneric: "Ein Agent ist auf einen Fehler gestoßen",
    test: "Push-Benachrichtigungen funktionieren",
    fallback: "Neue Aktivität auf deinem Computer",
  },
  fr: {
    appName: "Codeg",
    turnComplete: "{agent} a terminé de répondre",
    turnCompleteGeneric: "Un agent a terminé de répondre",
    permissionRequest: "{agent} a besoin de votre autorisation",
    permissionRequestGeneric: "Un agent a besoin de votre autorisation",
    questionRequest: "{agent} attend votre réponse",
    questionRequestGeneric: "Un agent attend votre réponse",
    error: "{agent} a rencontré une erreur",
    errorGeneric: "Un agent a rencontré une erreur",
    test: "Les notifications push fonctionnent",
    fallback: "Il y a du nouveau sur votre ordinateur",
  },
  pt: {
    appName: "Codeg",
    turnComplete: "{agent} terminou de responder",
    turnCompleteGeneric: "Um agente terminou de responder",
    permissionRequest: "{agent} precisa da sua permissão",
    permissionRequestGeneric: "Um agente precisa da sua permissão",
    questionRequest: "{agent} está aguardando sua resposta",
    questionRequestGeneric: "Um agente está aguardando sua resposta",
    error: "{agent} encontrou um erro",
    errorGeneric: "Um agente encontrou um erro",
    test: "As notificações push estão funcionando",
    fallback: "Há novidades no seu computador",
  },
  ar: {
    appName: "Codeg",
    turnComplete: "{agent} أنهى الاستجابة",
    turnCompleteGeneric: "أنهى أحد الوكلاء الاستجابة",
    permissionRequest: "{agent} يحتاج إلى إذنك",
    permissionRequestGeneric: "يحتاج أحد الوكلاء إلى إذنك",
    questionRequest: "{agent} ينتظر إجابتك",
    questionRequestGeneric: "ينتظر أحد الوكلاء إجابتك",
    error: "واجه {agent} خطأً",
    errorGeneric: "واجه أحد الوكلاء خطأً",
    test: "إشعارات الدفع تعمل بشكل صحيح",
    fallback: "هناك نشاط جديد على جهاز الكمبيوتر",
  },
}
