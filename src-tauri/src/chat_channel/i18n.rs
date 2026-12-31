use codeg_protocol::agent::{NoSource, OutReason, PickOutcome};
use codeg_protocol::models::agent::BUILTIN_AGENT_TYPES;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Lang {
    #[default]
    En,
    ZhCn,
    ZhTw,
    Ja,
    Ko,
    Es,
    De,
    Fr,
    Pt,
    Ar,
    Ru,
}

impl Lang {
    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "en" => Lang::En,
            "zh-cn" | "zh-CN" | "zh_CN" => Lang::ZhCn,
            "zh-tw" | "zh-TW" | "zh_TW" => Lang::ZhTw,
            "ja" => Lang::Ja,
            "ko" => Lang::Ko,
            "es" => Lang::Es,
            "de" => Lang::De,
            "fr" => Lang::Fr,
            "pt" => Lang::Pt,
            "ar" => Lang::Ar,
            "ru" | "ru-RU" | "ru_RU" => Lang::Ru,
            _ => Lang::En,
        }
    }
}

// ── Event messages ──

pub fn turn_complete_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "会话完成",
        Lang::ZhTw => "對話完成",
        Lang::Ja => "セッション完了",
        Lang::Ko => "세션 완료",
        Lang::Es => "Sesión completada",
        Lang::De => "Sitzung abgeschlossen",
        Lang::Fr => "Session terminée",
        Lang::Pt => "Sessão concluída",
        Lang::Ar => "اكتملت الجلسة",
        Lang::Ru => "Ход завершен",
        Lang::En => "Turn Complete",
    }
}

pub fn turn_complete_body(lang: Lang, agent_type: &str) -> String {
    match lang {
        Lang::ZhCn => format!("{agent_type} 会话已完成"),
        Lang::ZhTw => format!("{agent_type} 對話已完成"),
        Lang::Ja => format!("{agent_type} セッションが完了しました"),
        Lang::Ko => format!("{agent_type} 세션이 완료되었습니다"),
        Lang::Es => format!("{agent_type} sesión completada"),
        Lang::De => format!("{agent_type} Sitzung abgeschlossen"),
        Lang::Fr => format!("Session {agent_type} terminée"),
        Lang::Pt => format!("Sessão {agent_type} concluída"),
        Lang::Ar => format!("اكتملت جلسة {agent_type}"),
        Lang::Ru => format!("Сессия {agent_type} завершена"),
        Lang::En => format!("{agent_type} session completed"),
    }
}

pub fn stop_reason_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "结束原因",
        Lang::ZhTw => "結束原因",
        Lang::Ja => "終了理由",
        Lang::Ko => "종료 사유",
        Lang::Es => "Motivo de fin",
        Lang::De => "Beendigungsgrund",
        Lang::Fr => "Raison de fin",
        Lang::Pt => "Motivo do término",
        Lang::Ar => "سبب الانتهاء",
        Lang::Ru => "Причина остановки",
        Lang::En => "Stop Reason",
    }
}

pub fn stop_reason_end_turn(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "正常结束",
        Lang::ZhTw => "正常結束",
        Lang::Ja => "正常終了",
        Lang::Ko => "정상 종료",
        Lang::Es => "Finalizado",
        Lang::De => "Normal beendet",
        Lang::Fr => "Terminé normalement",
        Lang::Pt => "Finalizado",
        Lang::Ar => "انتهى بشكل طبيعي",
        Lang::Ru => "Завершено",
        Lang::En => "Completed",
    }
}

pub fn stop_reason_cancelled(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "已取消",
        Lang::ZhTw => "已取消",
        Lang::Ja => "キャンセル",
        Lang::Ko => "취소됨",
        Lang::Es => "Cancelado",
        Lang::De => "Abgebrochen",
        Lang::Fr => "Annulé",
        Lang::Pt => "Cancelado",
        Lang::Ar => "تم الإلغاء",
        Lang::Ru => "Отменено",
        Lang::En => "Cancelled",
    }
}

pub fn agent_error_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "代理错误",
        Lang::ZhTw => "代理錯誤",
        Lang::Ja => "エージェントエラー",
        Lang::Ko => "에이전트 오류",
        Lang::Es => "Error del agente",
        Lang::De => "Agent-Fehler",
        Lang::Fr => "Erreur de l'agent",
        Lang::Pt => "Erro do agente",
        Lang::Ar => "خطأ في الوكيل",
        Lang::Ru => "Ошибка агента",
        Lang::En => "Agent Error",
    }
}

/// What became of an agent, and what to do about it where the error's `code`
/// says so; the rest is told in general. `agent` is its display name.
pub fn agent_error_body(lang: Lang, agent: &str, code: Option<&str>) -> String {
    match code {
        Some("process_exited") => agent_closed(lang, agent),
        // Codeg has no sign-in to run for an agent that isn't built in.
        Some("agent_auth_required") if !is_builtin(agent) => custom_agent_signed_out(lang, agent),
        Some("agent_auth_required") => agent_signed_out(lang, agent),
        Some("agent_runtime_outdated") => agent_outdated(lang, agent),
        Some("source_not_in_effect") => agent_on_another_connection(lang, agent),
        Some("workspace_trust_declined") => agent_in_an_untrusted_folder(lang, agent),
        _ => agent_failed(lang, agent),
    }
}

fn agent_failed(lang: Lang, agent_type: &str) -> String {
    match lang {
        Lang::ZhCn => format!("{agent_type} 发生错误"),
        Lang::ZhTw => format!("{agent_type} 發生錯誤"),
        Lang::Ja => format!("{agent_type} でエラーが発生しました"),
        Lang::Ko => format!("{agent_type}에서 오류 발생"),
        Lang::Es => format!("{agent_type} encontró un error"),
        Lang::De => format!("{agent_type} hat einen Fehler"),
        Lang::Fr => format!("{agent_type} a rencontré une erreur"),
        Lang::Pt => format!("{agent_type} encontrou um erro"),
        Lang::Ar => format!("حدث خطأ في {agent_type}"),
        Lang::Ru => format!("В работе {agent_type} произошла ошибка"),
        Lang::En => format!("{agent_type} encountered an error"),
    }
}

fn agent_closed(lang: Lang, agent: &str) -> String {
    match lang {
        Lang::ZhCn => format!("{agent} 意外退出。在它的会话中再发一条消息即可继续。"),
        Lang::ZhTw => format!("{agent} 意外結束。在它的對話中再傳送一則訊息即可繼續。"),
        Lang::Ja => {
            format!("{agent} が予期せず終了しました。その会話でメッセージを送ると続けられます。")
        }
        Lang::Ko => format!(
            "{agent}이(가) 예기치 않게 종료되었습니다. 해당 대화에서 메시지를 보내면 이어집니다."
        ),
        Lang::Es => format!(
            "{agent} se cerró de forma inesperada. Envía un mensaje en su conversación para \
             continuar."
        ),
        Lang::De => format!(
            "{agent} wurde unerwartet beendet. Sende eine Nachricht in der Unterhaltung, um \
             fortzufahren."
        ),
        Lang::Fr => format!(
            "{agent} s'est arrêté de manière inattendue. Envoyez un message dans sa conversation \
             pour continuer."
        ),
        Lang::Pt => format!(
            "{agent} encerrou inesperadamente. Envie uma mensagem na conversa para continuar."
        ),
        Lang::Ar => format!("توقف {agent} بشكل غير متوقع. أرسل رسالة في محادثته للمتابعة."),
        Lang::Ru => format!("Работа {agent} неожиданно завершилась. Отправьте сообщение в разговоре с этим агентом, чтобы продолжить."),
        Lang::En => {
            format!("{agent} closed unexpectedly. Send a message in its conversation to go on.")
        }
    }
}

fn agent_signed_out(lang: Lang, agent: &str) -> String {
    match lang {
        Lang::ZhCn => format!(
            "{agent} 需要登录。请在 Codeg 的 设置 → 智能体 → {agent} 中登录，然后重新发送消息。"
        ),
        Lang::ZhTw => format!(
            "{agent} 需要登入。請在 Codeg 的 設定 → 智能體 → {agent} 中登入，然後重新傳送訊息。"
        ),
        Lang::Ja => format!(
            "{agent} にはサインインが必要です。\
             Codeg の 設定 → エージェント → {agent} でサインインしてから、\
             もう一度メッセージを送ってください。"
        ),
        Lang::Ko => format!(
            "{agent}에 로그인해야 합니다. Codeg의 설정 → 에이전트 → {agent}에서 로그인한 뒤 \
             메시지를 다시 보내 주세요."
        ),
        Lang::Es => format!(
            "{agent} necesita que inicies sesión. Hazlo en Codeg, en Ajustes → Agentes → {agent}, \
             y vuelve a enviar el mensaje."
        ),
        Lang::De => format!(
            "{agent} braucht eine Anmeldung. Melde dich in Codeg unter Einstellungen → Agenten → \
             {agent} an und sende die Nachricht erneut."
        ),
        Lang::Fr => format!(
            "{agent} demande une connexion. Connectez-vous dans Codeg, sous Paramètres → Agents → \
             {agent}, puis renvoyez le message."
        ),
        Lang::Pt => format!(
            "{agent} precisa que você entre na conta. Entre no Codeg, em Definições → Agentes → \
             {agent}, e envie a mensagem de novo."
        ),
        Lang::Ar => format!(
            "يحتاج {agent} إلى تسجيل الدخول. سجّل الدخول في Codeg من الإعدادات ← الوكلاء ← \
             {agent}، ثم أعد إرسال الرسالة."
        ),
        Lang::Ru => format!("Для {agent} нужно войти в учетную запись. Сделайте это в Codeg: Настройки → Агенты → {agent}, затем отправьте сообщение еще раз."),
        Lang::En => format!(
            "{agent} needs you to sign in. Do that in Codeg under Settings → Agents → {agent}, \
             then send the message again."
        ),
    }
}

fn is_builtin(agent: &str) -> bool {
    BUILTIN_AGENT_TYPES
        .iter()
        .any(|kind| kind.to_string() == agent)
}

fn custom_agent_signed_out(lang: Lang, agent: &str) -> String {
    match lang {
        Lang::ZhCn => format!(
            "{agent} 需要登录，Codeg 不能替它登录。\
             请在运行 Codeg 的电脑上用 {agent} 自己的命令登录，然后重新发送消息。"
        ),
        Lang::ZhTw => format!(
            "{agent} 需要登入，Codeg 不能替它登入。\
             請在執行 Codeg 的電腦上用 {agent} 自己的命令登入，然後重新傳送訊息。"
        ),
        Lang::Ja => format!(
            "{agent} にはサインインが必要ですが、Codeg からはサインインできません。\
             Codeg を実行しているコンピューターで {agent} 自身のコマンドを使ってサインインしてから、\
             もう一度メッセージを送ってください。"
        ),
        Lang::Ko => format!(
            "{agent}에 로그인해야 하지만 Codeg가 대신 로그인할 수 없습니다. Codeg를 실행하는 \
             컴퓨터에서 {agent} 자체 명령으로 로그인한 뒤 메시지를 다시 보내 주세요."
        ),
        Lang::Es => format!(
            "{agent} necesita que inicies sesión y Codeg no puede hacerlo por ti. Inicia sesión \
             con el comando propio de {agent} en el ordenador donde se ejecuta Codeg y vuelve a \
             enviar el mensaje."
        ),
        Lang::De => format!(
            "{agent} braucht eine Anmeldung, die Codeg nicht für dich übernehmen kann. Melde dich \
             auf dem Computer, auf dem Codeg läuft, mit dem eigenen Befehl von {agent} an und \
             sende die Nachricht erneut."
        ),
        Lang::Fr => format!(
            "{agent} demande une connexion, que Codeg ne peut pas faire à votre place. \
             Connectez-vous avec la commande propre à {agent} sur l'ordinateur où Codeg \
             s'exécute, puis renvoyez le message."
        ),
        Lang::Pt => format!(
            "{agent} precisa que você entre na conta, e o Codeg não pode fazer isso por você. \
             Entre com o comando do próprio {agent} no computador que executa o Codeg e envie a \
             mensagem de novo."
        ),
        Lang::Ar => format!(
            "يحتاج {agent} إلى تسجيل الدخول، ولا يستطيع Codeg فعل ذلك نيابةً عنك. سجّل الدخول \
             بالأمر الخاص بـ {agent} على الحاسوب الذي يعمل عليه Codeg، ثم أعد إرسال الرسالة."
        ),
        Lang::Ru => format!("Для {agent} нужно войти в учетную запись, и Codeg не может сделать это за вас. Войдите собственной командой {agent} на компьютере, где запущен Codeg, затем отправьте сообщение еще раз."),
        Lang::En => format!(
            "{agent} needs you to sign in, and Codeg can't do that for you. Sign in with \
             {agent}'s own command on the computer that runs Codeg, then send the message again."
        ),
    }
}

fn agent_outdated(lang: Lang, agent: &str) -> String {
    match lang {
        Lang::ZhCn => format!(
            "{agent} 版本过旧，无法配合当前版本的 Codeg 使用。\
             请在 Codeg 的 设置 → 智能体 → {agent} 中更新，然后重新发送消息。"
        ),
        Lang::ZhTw => format!(
            "{agent} 版本過舊，無法搭配目前版本的 Codeg 使用。\
             請在 Codeg 的 設定 → 智能體 → {agent} 中更新，然後重新傳送訊息。"
        ),
        Lang::Ja => format!(
            "{agent} はこのバージョンの Codeg には古すぎます。\
             Codeg の 設定 → エージェント → {agent} で更新してから、\
             もう一度メッセージを送ってください。"
        ),
        Lang::Ko => format!(
            "{agent}이(가) 이 Codeg 버전에 비해 너무 오래되었습니다. Codeg의 설정 → 에이전트 → \
             {agent}에서 업데이트한 뒤 메시지를 다시 보내 주세요."
        ),
        Lang::Es => format!(
            "{agent} es demasiado antiguo para esta versión de Codeg. Actualízalo en Codeg, en \
             Ajustes → Agentes → {agent}, y vuelve a enviar el mensaje."
        ),
        Lang::De => format!(
            "{agent} ist für diese Version von Codeg zu alt. Aktualisiere es in Codeg unter \
             Einstellungen → Agenten → {agent} und sende die Nachricht erneut."
        ),
        Lang::Fr => format!(
            "{agent} est trop ancien pour cette version de Codeg. Mettez-le à jour dans Codeg, \
             sous Paramètres → Agents → {agent}, puis renvoyez le message."
        ),
        Lang::Pt => format!(
            "{agent} é antigo demais para esta versão do Codeg. Atualize-o no Codeg, em \
             Definições → Agentes → {agent}, e envie a mensagem de novo."
        ),
        Lang::Ar => format!(
            "{agent} قديم جدًا بالنسبة إلى هذا الإصدار من Codeg. حدّثه في Codeg من الإعدادات ← \
             الوكلاء ← {agent}، ثم أعد إرسال الرسالة."
        ),
        Lang::Ru => format!("Версия {agent} слишком старая для этой версии Codeg. Обновите ее в Codeg: Настройки → Агенты → {agent}, затем отправьте сообщение еще раз."),
        Lang::En => format!(
            "{agent} is too old for this version of Codeg. Update it in Codeg under Settings → \
             Agents → {agent}, then send the message again."
        ),
    }
}

fn agent_on_another_connection(lang: Lang, agent: &str) -> String {
    match lang {
        Lang::ZhCn => format!(
            "{agent} 实际使用的不是它的会话的接入方式，因此没有发送任何消息。\
             请在 Codeg 中打开该会话，换一个接入方式。"
        ),
        Lang::ZhTw => format!(
            "{agent} 實際使用的不是它的對話的接入方式，因此沒有傳送任何訊息。\
             請在 Codeg 中開啟該對話，換一個接入方式。"
        ),
        Lang::Ja => format!(
            "{agent} が会話の接続とは別の接続で動いているため、何も送信していません。\
             Codeg でその会話を開き、別の接続を選んでください。"
        ),
        Lang::Ko => format!(
            "{agent}이(가) 대화의 연결이 아닌 다른 연결로 실행되고 있어 아무것도 보내지 \
             않았습니다. Codeg에서 해당 대화를 열고 다른 연결을 선택해 주세요."
        ),
        Lang::Es => format!(
            "{agent} no está usando la conexión de su conversación, así que no se ha enviado \
             nada. Abre la conversación en Codeg y elige otra conexión."
        ),
        Lang::De => format!(
            "{agent} läuft nicht über die Verbindung seiner Unterhaltung, daher wurde nichts \
             gesendet. Öffne die Unterhaltung in Codeg und wähle eine andere Verbindung."
        ),
        Lang::Fr => format!(
            "{agent} n'utilise pas la connexion de sa conversation, rien n'a donc été envoyé. \
             Ouvrez la conversation dans Codeg et choisissez une autre connexion."
        ),
        Lang::Pt => format!(
            "{agent} não está usando a conexão da conversa, então nada foi enviado. Abra a \
             conversa no Codeg e escolha outra conexão."
        ),
        Lang::Ar => format!(
            "لا يعمل {agent} على الاتصال الذي تستخدمه محادثته، لذلك لم يُرسَل أي شيء. افتح \
             المحادثة في Codeg واختر اتصالًا آخر."
        ),
        Lang::Ru => format!("{agent} работает не через то подключение, которое использует разговор, поэтому ничего не отправлено. Откройте разговор в Codeg и выберите другое подключение."),
        Lang::En => format!(
            "{agent} isn't running on the connection its conversation uses, so nothing was sent. \
             Open the conversation in Codeg and choose another connection."
        ),
    }
}

fn agent_in_an_untrusted_folder(lang: Lang, agent: &str) -> String {
    match lang {
        Lang::ZhCn => format!(
            "{agent} 未启动：你选择了不信任此文件夹。如需继续，请重新发送消息，\
             并在 Codeg 询问时选择信任。"
        ),
        Lang::ZhTw => format!(
            "{agent} 未啟動：你選擇了不信任此資料夾。如需繼續，請重新傳送訊息，\
             並在 Codeg 詢問時選擇信任。"
        ),
        Lang::Ja => format!(
            "{agent} は起動しませんでした。このフォルダーを信頼しないことを選んだためです。\
             続けるには、もう一度メッセージを送り、Codeg に聞かれたら信頼を選んでください。"
        ),
        Lang::Ko => format!(
            "{agent}이(가) 시작되지 않았습니다. 이 폴더를 신뢰하지 않기로 선택했습니다. \
             계속하려면 메시지를 다시 보내고 Codeg가 물으면 신뢰를 선택해 주세요."
        ),
        Lang::Es => format!(
            "{agent} no se inició: elegiste no confiar en la carpeta. Para continuar, vuelve a \
             enviar el mensaje y confía en ella cuando Codeg lo pregunte."
        ),
        Lang::De => format!(
            "{agent} wurde nicht gestartet: Du hast dem Ordner nicht vertraut. Um fortzufahren, \
             sende die Nachricht erneut und vertraue ihm, wenn Codeg fragt."
        ),
        Lang::Fr => format!(
            "{agent} n'a pas démarré : vous avez choisi de ne pas faire confiance au dossier. \
             Pour continuer, renvoyez le message et faites-lui confiance quand Codeg le demande."
        ),
        Lang::Pt => format!(
            "{agent} não foi iniciado: você escolheu não confiar na pasta. Para continuar, envie \
             a mensagem de novo e confie nela quando o Codeg perguntar."
        ),
        Lang::Ar => format!(
            "لم يبدأ {agent}: اخترتَ عدم الوثوق بالمجلد. للمتابعة، أعد إرسال الرسالة وثِق به عندما \
             يسألك Codeg."
        ),
        Lang::Ru => format!("{agent} не запущен: вы решили не доверять этой папке. Чтобы продолжить, отправьте сообщение еще раз и подтвердите доверие к папке, когда Codeg спросит."),
        Lang::En => format!(
            "{agent} didn't start: you chose not to trust the folder. To go on, send the message \
             again and trust the folder when Codeg asks."
        ),
    }
}

pub fn error_message_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "错误信息",
        Lang::ZhTw => "錯誤訊息",
        Lang::Ja => "エラーメッセージ",
        Lang::Ko => "오류 메시지",
        Lang::Es => "Mensaje de error",
        Lang::De => "Fehlermeldung",
        Lang::Fr => "Message d'erreur",
        Lang::Pt => "Mensagem de erro",
        Lang::Ar => "رسالة الخطأ",
        Lang::Ru => "Сообщение об ошибке",
        Lang::En => "Error Message",
    }
}

// ── Permission request (global event push) ──

pub fn permission_request_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "权限请求",
        Lang::ZhTw => "權限請求",
        Lang::Ja => "権限リクエスト",
        Lang::Ko => "권한 요청",
        Lang::Es => "Solicitud de permiso",
        Lang::De => "Berechtigungsanfrage",
        Lang::Fr => "Demande d'autorisation",
        Lang::Pt => "Solicitação de permissão",
        Lang::Ar => "طلب إذن",
        Lang::Ru => "Запрос разрешения",
        Lang::En => "Permission Request",
    }
}

pub fn permission_request_body(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "智能体正在请求权限，请在 Codeg 中查看并批准。",
        Lang::ZhTw => "智慧代理正在請求權限，請在 Codeg 中查看並批准。",
        Lang::Ja => "エージェントが権限を要求しています。Codeg で確認して承認してください。",
        Lang::Ko => "에이전트가 권한을 요청하고 있습니다. Codeg에서 확인하고 승인하세요.",
        Lang::Es => "Un agente solicita permiso. Revísalo y apruébalo en Codeg.",
        Lang::De => "Ein Agent fordert eine Berechtigung an. Bitte in Codeg prüfen und genehmigen.",
        Lang::Fr => "Un agent demande une autorisation. Vérifiez-la et approuvez-la dans Codeg.",
        Lang::Pt => "Um agente está solicitando permissão. Revise e aprove no Codeg.",
        Lang::Ar => "يطلب أحد الوكلاء إذنًا. يرجى مراجعته والموافقة عليه في Codeg.",
        Lang::Ru => "Агент запрашивает разрешение. Проверьте и разрешите в Codeg.",
        Lang::En => "An agent is requesting permission. Review and approve it in Codeg.",
    }
}

pub fn permission_operation_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "请求操作",
        Lang::ZhTw => "請求操作",
        Lang::Ja => "要求された操作",
        Lang::Ko => "요청된 작업",
        Lang::Es => "Operación solicitada",
        Lang::De => "Angeforderte Aktion",
        Lang::Fr => "Opération demandée",
        Lang::Pt => "Operação solicitada",
        Lang::Ar => "العملية المطلوبة",
        Lang::Ru => "Запрошенная операция",
        Lang::En => "Requested operation",
    }
}

// ── User message (global event push) ──

pub fn user_message_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "用户消息",
        Lang::ZhTw => "使用者訊息",
        Lang::Ja => "ユーザーメッセージ",
        Lang::Ko => "사용자 메시지",
        Lang::Es => "Mensaje del usuario",
        Lang::De => "Benutzernachricht",
        Lang::Fr => "Message de l'utilisateur",
        Lang::Pt => "Mensagem do usuário",
        Lang::Ar => "رسالة المستخدم",
        Lang::Ru => "Сообщение пользователя",
        Lang::En => "User Message",
    }
}

// ── Agent question (global event push) ──

pub fn question_request_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "智能体提问",
        Lang::ZhTw => "智慧代理提問",
        Lang::Ja => "エージェントからの質問",
        Lang::Ko => "에이전트 질문",
        Lang::Es => "Pregunta del agente",
        Lang::De => "Frage des Agenten",
        Lang::Fr => "Question de l'agent",
        Lang::Pt => "Pergunta do agente",
        Lang::Ar => "سؤال من الوكيل",
        Lang::Ru => "Вопрос агента",
        Lang::En => "Agent Question",
    }
}

pub fn question_request_body(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "智能体正在向你提问，请在 Codeg 中回答。",
        Lang::ZhTw => "智慧代理正在向你提問，請在 Codeg 中回答。",
        Lang::Ja => "エージェントが質問しています。Codeg で回答してください。",
        Lang::Ko => "에이전트가 질문하고 있습니다. Codeg에서 답변하세요.",
        Lang::Es => "Un agente te hace una pregunta. Respóndela en Codeg.",
        Lang::De => "Ein Agent stellt eine Frage. Bitte in Codeg beantworten.",
        Lang::Fr => "Un agent vous pose une question. Répondez-y dans Codeg.",
        Lang::Pt => "Um agente está fazendo uma pergunta. Responda no Codeg.",
        Lang::Ar => "يطرح أحد الوكلاء سؤالاً. يرجى الإجابة عليه في Codeg.",
        Lang::Ru => "Агент задает вопрос. Ответьте на него в Codeg.",
        Lang::En => "An agent is asking a question. Answer it in Codeg.",
    }
}

/// Field-label fallback for a question whose `header` chip is empty.
pub fn question_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "问题",
        Lang::ZhTw => "問題",
        Lang::Ja => "質問",
        Lang::Ko => "질문",
        Lang::Es => "Pregunta",
        Lang::De => "Frage",
        Lang::Fr => "Question",
        Lang::Pt => "Pergunta",
        Lang::Ar => "سؤال",
        Lang::Ru => "Вопрос",
        Lang::En => "Question",
    }
}

// ── Daily report ──

pub fn daily_report_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "每日编码报告",
        Lang::ZhTw => "每日編碼報告",
        Lang::Ja => "日次コーディングレポート",
        Lang::Ko => "일일 코딩 보고서",
        Lang::Es => "Informe diario de codificación",
        Lang::De => "Täglicher Coding-Bericht",
        Lang::Fr => "Rapport de codage quotidien",
        Lang::Pt => "Relatório diário de codificação",
        Lang::Ar => "تقرير البرمجة اليومي",
        Lang::Ru => "Ежедневный отчет о разработке",
        Lang::En => "Daily Coding Report",
    }
}

pub fn daily_report_summary(lang: Lang, date: &str) -> String {
    match lang {
        Lang::ZhCn => format!("今日编码活动汇总 ({date})"),
        Lang::ZhTw => format!("今日編碼活動匯總 ({date})"),
        Lang::Ja => format!("本日のコーディング活動まとめ ({date})"),
        Lang::Ko => format!("오늘의 코딩 활동 요약 ({date})"),
        Lang::Es => format!("Resumen de actividad de codificación ({date})"),
        Lang::De => format!("Coding-Aktivitätszusammenfassung ({date})"),
        Lang::Fr => format!("Résumé de l'activité de codage ({date})"),
        Lang::Pt => format!("Resumo da atividade de codificação ({date})"),
        Lang::Ar => format!("ملخص نشاط البرمجة ({date})"),
        Lang::Ru => format!("Сводка работы за день ({date})"),
        Lang::En => format!("Daily coding activity summary ({date})"),
    }
}

pub fn total_sessions(lang: Lang, count: u32) -> String {
    match lang {
        Lang::ZhCn => format!("会话总数: {count}"),
        Lang::ZhTw => format!("對話總數: {count}"),
        Lang::Ja => format!("セッション合計: {count}"),
        Lang::Ko => format!("총 세션: {count}"),
        Lang::Es => format!("Total de sesiones: {count}"),
        Lang::De => format!("Sitzungen gesamt: {count}"),
        Lang::Fr => format!("Sessions totales : {count}"),
        Lang::Pt => format!("Total de sessões: {count}"),
        Lang::Ar => format!("إجمالي الجلسات: {count}"),
        Lang::Ru => format!("Всего сессий: {count}"),
        Lang::En => format!("Total sessions: {count}"),
    }
}

pub fn by_agent_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "按代理分布:",
        Lang::ZhTw => "按代理分佈:",
        Lang::Ja => "エージェント別:",
        Lang::Ko => "에이전트별:",
        Lang::Es => "Por agente:",
        Lang::De => "Nach Agent:",
        Lang::Fr => "Par agent :",
        Lang::Pt => "Por agente:",
        Lang::Ar => "حسب الوكيل:",
        Lang::Ru => "По агентам:",
        Lang::En => "By agent:",
    }
}

pub fn agent_session_count(lang: Lang, agent: &str, count: u32) -> String {
    match lang {
        Lang::ZhCn => format!("{agent} - {count} 个会话"),
        Lang::ZhTw => format!("{agent} - {count} 個對話"),
        Lang::Ja => format!("{agent} - {count} セッション"),
        Lang::Ko => format!("{agent} - {count}개 세션"),
        Lang::Es => format!("{agent} - {count} sesiones"),
        Lang::De => format!("{agent} - {count} Sitzungen"),
        Lang::Fr => format!("{agent} - {count} sessions"),
        Lang::Pt => format!("{agent} - {count} sessões"),
        Lang::Ar => format!("{agent} - {count} جلسات"),
        Lang::Ru => format!("{agent} - сессий: {count}"),
        Lang::En => format!("{agent} - {count} sessions"),
    }
}

pub fn projects_label(lang: Lang, projects: &str) -> String {
    match lang {
        Lang::ZhCn => format!("涉及项目: {projects}"),
        Lang::ZhTw => format!("涉及專案: {projects}"),
        Lang::Ja => format!("関連プロジェクト: {projects}"),
        Lang::Ko => format!("관련 프로젝트: {projects}"),
        Lang::Es => format!("Proyectos: {projects}"),
        Lang::De => format!("Projekte: {projects}"),
        Lang::Fr => format!("Projets : {projects}"),
        Lang::Pt => format!("Projetos: {projects}"),
        Lang::Ar => format!("المشاريع: {projects}"),
        Lang::Ru => format!("Проекты: {projects}"),
        Lang::En => format!("Projects: {projects}"),
    }
}

pub fn key_activities_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "主要活动:",
        Lang::ZhTw => "主要活動:",
        Lang::Ja => "主な活動:",
        Lang::Ko => "주요 활동:",
        Lang::Es => "Actividades clave:",
        Lang::De => "Wichtige Aktivitäten:",
        Lang::Fr => "Activités principales :",
        Lang::Pt => "Atividades principais:",
        Lang::Ar => "الأنشطة الرئيسية:",
        Lang::Ru => "Основные действия:",
        Lang::En => "Key activities:",
    }
}

// ── Command responses ──

pub fn query_failed_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "查询失败",
        Lang::ZhTw => "查詢失敗",
        Lang::Ja => "クエリ失敗",
        Lang::Ko => "조회 실패",
        Lang::Es => "Error de consulta",
        Lang::De => "Abfrage fehlgeschlagen",
        Lang::Fr => "Échec de la requête",
        Lang::Pt => "Falha na consulta",
        Lang::Ar => "فشل الاستعلام",
        Lang::Ru => "Ошибка запроса",
        Lang::En => "Query Failed",
    }
}

pub fn untitled(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "(无标题)",
        Lang::ZhTw => "(無標題)",
        Lang::Ja => "(無題)",
        Lang::Ko => "(제목 없음)",
        Lang::Es => "(Sin título)",
        Lang::De => "(Ohne Titel)",
        Lang::Fr => "(Sans titre)",
        Lang::Pt => "(Sem título)",
        Lang::Ar => "(بدون عنوان)",
        Lang::Ru => "(Без названия)",
        Lang::En => "(Untitled)",
    }
}

pub fn search_no_results(lang: Lang, keyword: &str) -> String {
    match lang {
        Lang::ZhCn => format!("未找到包含 \"{keyword}\" 的会话"),
        Lang::ZhTw => format!("未找到包含 \"{keyword}\" 的對話"),
        Lang::Ja => format!("\"{keyword}\" を含むセッションが見つかりません"),
        Lang::Ko => format!("\"{keyword}\"을(를) 포함하는 대화를 찾을 수 없습니다"),
        Lang::Es => format!("No se encontraron conversaciones con \"{keyword}\""),
        Lang::De => format!("Keine Sitzungen mit \"{keyword}\" gefunden"),
        Lang::Fr => format!("Aucune session trouvée avec \"{keyword}\""),
        Lang::Pt => format!("Nenhuma sessão encontrada com \"{keyword}\""),
        Lang::Ar => format!("لم يتم العثور على جلسات تحتوي على \"{keyword}\""),
        Lang::Ru => format!("Разговоры по запросу «{keyword}» не найдены"),
        Lang::En => format!("No conversations found matching \"{keyword}\""),
    }
}

pub fn search_results_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "搜索结果",
        Lang::ZhTw => "搜尋結果",
        Lang::Ja => "検索結果",
        Lang::Ko => "검색 결과",
        Lang::Es => "Resultados",
        Lang::De => "Suchergebnisse",
        Lang::Fr => "Résultats",
        Lang::Pt => "Resultados",
        Lang::Ar => "نتائج البحث",
        Lang::Ru => "Результаты поиска",
        Lang::En => "Search Results",
    }
}

pub fn search_results_count_title(lang: Lang, keyword: &str, count: usize) -> String {
    match lang {
        Lang::ZhCn => format!("搜索 \"{keyword}\" - {count} 条结果"),
        Lang::ZhTw => format!("搜尋 \"{keyword}\" - {count} 條結果"),
        Lang::Ja => format!("\"{keyword}\" の検索 - {count} 件"),
        Lang::Ko => format!("\"{keyword}\" 검색 - {count}건"),
        Lang::Es => format!("Buscar \"{keyword}\" - {count} resultados"),
        Lang::De => format!("Suche \"{keyword}\" - {count} Ergebnisse"),
        Lang::Fr => format!("Recherche \"{keyword}\" - {count} résultats"),
        Lang::Pt => format!("Busca \"{keyword}\" - {count} resultados"),
        Lang::Ar => format!("بحث \"{keyword}\" - {count} نتائج"),
        Lang::Ru => format!("Поиск «{keyword}» - результатов: {count}"),
        Lang::En => format!("Search \"{keyword}\" - {count} results"),
    }
}

pub fn no_activity_today(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "今日暂无编码活动",
        Lang::ZhTw => "今日暫無編碼活動",
        Lang::Ja => "本日のコーディング活動はありません",
        Lang::Ko => "오늘 코딩 활동이 없습니다",
        Lang::Es => "Sin actividad de codificación hoy",
        Lang::De => "Heute keine Coding-Aktivität",
        Lang::Fr => "Aucune activité de codage aujourd'hui",
        Lang::Pt => "Nenhuma atividade de codificação hoje",
        Lang::Ar => "لا يوجد نشاط برمجة اليوم",
        Lang::Ru => "Сегодня работы с кодом не было",
        Lang::En => "No coding activity today",
    }
}

pub fn today_activity_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "今日活动",
        Lang::ZhTw => "今日活動",
        Lang::Ja => "本日の活動",
        Lang::Ko => "오늘의 활동",
        Lang::Es => "Actividad de hoy",
        Lang::De => "Heutige Aktivität",
        Lang::Fr => "Activité du jour",
        Lang::Pt => "Atividade de hoje",
        Lang::Ar => "نشاط اليوم",
        Lang::Ru => "Активность за сегодня",
        Lang::En => "Today's Activity",
    }
}

pub fn today_activity_date_title(lang: Lang, date: &str) -> String {
    match lang {
        Lang::ZhCn => format!("今日活动 ({date})"),
        Lang::ZhTw => format!("今日活動 ({date})"),
        Lang::Ja => format!("本日の活動 ({date})"),
        Lang::Ko => format!("오늘의 활동 ({date})"),
        Lang::Es => format!("Actividad de hoy ({date})"),
        Lang::De => format!("Heutige Aktivität ({date})"),
        Lang::Fr => format!("Activité du jour ({date})"),
        Lang::Pt => format!("Atividade de hoje ({date})"),
        Lang::Ar => format!("نشاط اليوم ({date})"),
        Lang::Ru => format!("Активность за сегодня ({date})"),
        Lang::En => format!("Today's Activity ({date})"),
    }
}

pub fn agent_count(lang: Lang, agent: &str, count: u32) -> String {
    match lang {
        Lang::ZhCn => format!("{agent} - {count} 个"),
        Lang::ZhTw => format!("{agent} - {count} 個"),
        Lang::Ja => format!("{agent} - {count} 件"),
        Lang::Ko => format!("{agent} - {count}개"),
        Lang::Es | Lang::De | Lang::Fr | Lang::Pt | Lang::Ar | Lang::Ru | Lang::En => {
            format!("{agent} - {count}")
        }
    }
}

pub fn recent_activity_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "最近活动:",
        Lang::ZhTw => "最近活動:",
        Lang::Ja => "最近の活動:",
        Lang::Ko => "최근 활동:",
        Lang::Es => "Actividad reciente:",
        Lang::De => "Letzte Aktivität:",
        Lang::Fr => "Activité récente :",
        Lang::Pt => "Atividade recente:",
        Lang::Ar => "النشاط الأخير:",
        Lang::Ru => "Недавняя активность:",
        Lang::En => "Recent activity:",
    }
}

pub fn no_active_channels(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "暂无活跃渠道",
        Lang::ZhTw => "暫無活躍頻道",
        Lang::Ja => "アクティブなチャンネルなし",
        Lang::Ko => "활성 채널 없음",
        Lang::Es => "Sin canales activos",
        Lang::De => "Keine aktiven Kanäle",
        Lang::Fr => "Aucun canal actif",
        Lang::Pt => "Nenhum canal ativo",
        Lang::Ar => "لا توجد قنوات نشطة",
        Lang::Ru => "Нет активных каналов",
        Lang::En => "No active channels",
    }
}

pub fn channel_status_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "渠道状态",
        Lang::ZhTw => "頻道狀態",
        Lang::Ja => "チャンネル状況",
        Lang::Ko => "채널 상태",
        Lang::Es => "Estado de canales",
        Lang::De => "Kanalstatus",
        Lang::Fr => "Statut des canaux",
        Lang::Pt => "Status dos canais",
        Lang::Ar => "حالة القنوات",
        Lang::Ru => "Состояние каналов",
        Lang::En => "Channel Status",
    }
}

pub fn help_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "Codeg Bot 帮助",
        Lang::ZhTw => "Codeg Bot 幫助",
        Lang::Ja => "Codeg Bot ヘルプ",
        Lang::Ko => "Codeg Bot 도움말",
        Lang::Es => "Ayuda de Codeg Bot",
        Lang::De => "Codeg Bot Hilfe",
        Lang::Fr => "Aide Codeg Bot",
        Lang::Pt => "Ajuda do Codeg Bot",
        Lang::Ar => "مساعدة Codeg Bot",
        Lang::Ru => "Справка бота Codeg",
        Lang::En => "Codeg Bot Help",
    }
}

pub fn help_body(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!(
            "{prefix}folder - 选择工作目录\n\
             {prefix}agent - 选择 Agent\n\
             {prefix}task <描述> - 创建会话并执行任务\n\
             {prefix}sessions - 当前目录的活跃会话\n\
             {prefix}resume [ID] - 最近会话 / 恢复指定会话\n\
             {prefix}cancel - 取消当前任务\n\
             {prefix}approve [always] - 批准权限请求\n\
             {prefix}deny - 拒绝权限请求\n\
             \n\
             {prefix}search <关键词> - 搜索会话\n\
             {prefix}today - 今日活动汇总\n\
             {prefix}status - 渠道连接状态\n\
             {prefix}help - 显示帮助\n\
             \n\
             有活跃会话时，直接发文本即可继续对话"
        ),
        Lang::ZhTw => format!(
            "{prefix}folder - 選擇工作目錄\n\
             {prefix}agent - 選擇 Agent\n\
             {prefix}task <描述> - 建立對話並執行任務\n\
             {prefix}sessions - 當前目錄的活躍對話\n\
             {prefix}resume [ID] - 最近對話 / 恢復指定對話\n\
             {prefix}cancel - 取消當前任務\n\
             {prefix}approve [always] - 批准權限請求\n\
             {prefix}deny - 拒絕權限請求\n\
             \n\
             {prefix}search <關鍵字> - 搜尋對話\n\
             {prefix}today - 今日活動匯總\n\
             {prefix}status - 頻道連線狀態\n\
             {prefix}help - 顯示幫助\n\
             \n\
             有活躍對話時，直接發文字即可繼續對話"
        ),
        Lang::Ja => format!(
            "{prefix}folder - 作業フォルダを選択\n\
             {prefix}agent - エージェントを選択\n\
             {prefix}task <説明> - セッションを作成してタスクを実行\n\
             {prefix}sessions - フォルダ内のアクティブセッション\n\
             {prefix}resume [ID] - 最近のセッション / セッションを再開\n\
             {prefix}cancel - 現在のタスクをキャンセル\n\
             {prefix}approve [always] - 権限を承認\n\
             {prefix}deny - 権限を拒否\n\
             \n\
             {prefix}search <キーワード> - セッション検索\n\
             {prefix}today - 本日の活動まとめ\n\
             {prefix}status - チャンネル接続状況\n\
             {prefix}help - ヘルプを表示\n\
             \n\
             セッションがアクティブな場合、テキストを送信するだけで会話を続けられます"
        ),
        Lang::Ko => format!(
            "{prefix}folder - 작업 폴더 선택\n\
             {prefix}agent - 에이전트 선택\n\
             {prefix}task <설명> - 세션 생성 및 작업 실행\n\
             {prefix}sessions - 폴더 내 활성 세션\n\
             {prefix}resume [ID] - 최근 대화 / 세션 재개\n\
             {prefix}cancel - 현재 작업 취소\n\
             {prefix}approve [always] - 권한 승인\n\
             {prefix}deny - 권한 거부\n\
             \n\
             {prefix}search <키워드> - 대화 검색\n\
             {prefix}today - 오늘의 활동 요약\n\
             {prefix}status - 채널 연결 상태\n\
             {prefix}help - 도움말 표시\n\
             \n\
             세션이 활성화된 경우 텍스트를 보내면 대화를 계속할 수 있습니다"
        ),
        Lang::Es => format!(
            "{prefix}folder - Seleccionar carpeta de trabajo\n\
             {prefix}agent - Seleccionar agente\n\
             {prefix}task <desc> - Crear sesion y ejecutar tarea\n\
             {prefix}sessions - Sesiones activas en la carpeta\n\
             {prefix}resume [ID] - Recientes / reanudar una sesion\n\
             {prefix}cancel - Cancelar tarea actual\n\
             {prefix}approve [always] - Aprobar permiso\n\
             {prefix}deny - Denegar permiso\n\
             \n\
             {prefix}search <palabra> - Buscar conversaciones\n\
             {prefix}today - Resumen de hoy\n\
             {prefix}status - Estado de canales\n\
             {prefix}help - Mostrar ayuda\n\
             \n\
             Cuando hay una sesion activa, simplemente escriba texto para continuar"
        ),
        Lang::De => format!(
            "{prefix}folder - Arbeitsordner auswahlen\n\
             {prefix}agent - Agent auswahlen\n\
             {prefix}task <Beschreibung> - Sitzung erstellen und Aufgabe ausfuhren\n\
             {prefix}sessions - Aktive Sitzungen im Ordner\n\
             {prefix}resume [ID] - Neueste Sitzungen / Sitzung fortsetzen\n\
             {prefix}cancel - Aktuelle Aufgabe abbrechen\n\
             {prefix}approve [always] - Berechtigung genehmigen\n\
             {prefix}deny - Berechtigung verweigern\n\
             \n\
             {prefix}search <Stichwort> - Sitzungen suchen\n\
             {prefix}today - Heutige Zusammenfassung\n\
             {prefix}status - Kanalstatus\n\
             {prefix}help - Hilfe anzeigen\n\
             \n\
             Bei aktiver Sitzung einfach Text eingeben, um das Gesprach fortzusetzen"
        ),
        Lang::Fr => format!(
            "{prefix}folder - Selectionner le dossier de travail\n\
             {prefix}agent - Selectionner l'agent\n\
             {prefix}task <desc> - Creer une session et executer une tache\n\
             {prefix}sessions - Sessions actives dans le dossier\n\
             {prefix}resume [ID] - Sessions recentes / reprendre une session\n\
             {prefix}cancel - Annuler la tache en cours\n\
             {prefix}approve [always] - Approuver la permission\n\
             {prefix}deny - Refuser la permission\n\
             \n\
             {prefix}search <mot-cle> - Rechercher des sessions\n\
             {prefix}today - Resume du jour\n\
             {prefix}status - Statut des canaux\n\
             {prefix}help - Afficher l'aide\n\
             \n\
             Lorsqu'une session est active, envoyez du texte pour continuer la conversation"
        ),
        Lang::Pt => format!(
            "{prefix}folder - Selecionar pasta de trabalho\n\
             {prefix}agent - Selecionar agente\n\
             {prefix}task <desc> - Criar sessao e executar tarefa\n\
             {prefix}sessions - Sessoes ativas na pasta\n\
             {prefix}resume [ID] - Recentes / retomar uma sessao\n\
             {prefix}cancel - Cancelar tarefa atual\n\
             {prefix}approve [always] - Aprovar permissao\n\
             {prefix}deny - Negar permissao\n\
             \n\
             {prefix}search <palavra> - Buscar sessoes\n\
             {prefix}today - Resumo de hoje\n\
             {prefix}status - Status dos canais\n\
             {prefix}help - Mostrar ajuda\n\
             \n\
             Quando uma sessao esta ativa, basta digitar texto para continuar a conversa"
        ),
        Lang::Ar => format!(
            "{prefix}folder - اختيار مجلد العمل\n\
             {prefix}agent - اختيار الوكيل\n\
             {prefix}task <وصف> - انشاء جلسة وتنفيذ مهمة\n\
             {prefix}sessions - الجلسات النشطة في المجلد\n\
             {prefix}resume [ID] - الجلسات الاخيرة / استئناف جلسة\n\
             {prefix}cancel - الغاء المهمة الحالية\n\
             {prefix}approve [always] - الموافقة على الاذن\n\
             {prefix}deny - رفض الاذن\n\
             \n\
             {prefix}search <كلمة> - البحث في الجلسات\n\
             {prefix}today - ملخص اليوم\n\
             {prefix}status - حالة القنوات\n\
             {prefix}help - عرض المساعدة\n\
             \n\
             عندما تكون الجلسة نشطة، ارسل نصا لمتابعة المحادثة"
        ),
        Lang::Ru => format!(
            "{prefix}folder - Выбрать рабочую папку\n\
             {prefix}agent - Выбрать агента\n\
             {prefix}task <desc> - Создать сессию и запустить задачу\n\
             {prefix}sessions - Активные сессии в папке\n\
             {prefix}resume [ID] - Недавние разговоры / возобновить сессию\n\
             {prefix}cancel - Отменить текущую задачу\n\
             {prefix}approve [always] - Разрешить действие\n\
             {prefix}deny - Отклонить запрос разрешения\n\
             \n\
             {prefix}search <keyword> - Поиск по разговорам\n\
             {prefix}today - Сводка за сегодня\n\
             {prefix}status - Состояние подключения каналов\n\
             {prefix}help - Показать справку\n\
             \n\
             Когда сессия активна, просто напишите текст, чтобы продолжить разговор"
        ),
        Lang::En => format!(
            "{prefix}folder - Select working folder\n\
             {prefix}agent - Select agent\n\
             {prefix}task <desc> - Create session & run task\n\
             {prefix}sessions - Active sessions in folder\n\
             {prefix}resume [ID] - Recent conversations / resume a session\n\
             {prefix}cancel - Cancel current task\n\
             {prefix}approve [always] - Approve permission\n\
             {prefix}deny - Deny permission\n\
             \n\
             {prefix}search <keyword> - Search conversations\n\
             {prefix}today - Today's activity summary\n\
             {prefix}status - Channel connection status\n\
             {prefix}help - Show help\n\
             \n\
             When a session is active, just type text to continue the conversation"
        ),
    }
}

// ── Command dispatcher messages ──

pub fn invalid_args_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "参数错误",
        Lang::ZhTw => "參數錯誤",
        Lang::Ja => "引数エラー",
        Lang::Ko => "인수 오류",
        Lang::Es => "Argumentos inválidos",
        Lang::De => "Ungültige Argumente",
        Lang::Fr => "Arguments invalides",
        Lang::Pt => "Argumentos inválidos",
        Lang::Ar => "وسيطات غير صالحة",
        Lang::Ru => "Неверные аргументы",
        Lang::En => "Invalid Arguments",
    }
}

pub fn search_usage(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!("用法: {prefix}search <关键词>"),
        Lang::ZhTw => format!("用法: {prefix}search <關鍵字>"),
        Lang::Ja => format!("使い方: {prefix}search <キーワード>"),
        Lang::Ko => format!("사용법: {prefix}search <키워드>"),
        Lang::Es => format!("Uso: {prefix}search <palabra>"),
        Lang::De => format!("Verwendung: {prefix}search <Stichwort>"),
        Lang::Fr => format!("Utilisation : {prefix}search <mot-clé>"),
        Lang::Pt => format!("Uso: {prefix}search <palavra>"),
        Lang::Ar => format!("الاستخدام: {prefix}search <كلمة>"),
        Lang::Ru => format!("Использование: {prefix}search <keyword>"),
        Lang::En => format!("Usage: {prefix}search <keyword>"),
    }
}

pub fn unknown_command(lang: Lang, prefix: &str, command: &str) -> String {
    match lang {
        Lang::ZhCn => format!("未知命令: {prefix}{command}\n输入 {prefix}help 查看可用命令"),
        Lang::ZhTw => format!("未知命令: {prefix}{command}\n輸入 {prefix}help 查看可用命令"),
        Lang::Ja => format!("不明なコマンド: {prefix}{command}\n{prefix}help でヘルプを表示"),
        Lang::Ko => format!("알 수 없는 명령: {prefix}{command}\n{prefix}help 로 도움말 보기"),
        Lang::Es => format!(
            "Comando desconocido: {prefix}{command}\nEscriba {prefix}help para ver los comandos"
        ),
        Lang::De => {
            format!("Unbekannter Befehl: {prefix}{command}\n{prefix}help für Hilfe eingeben")
        }
        Lang::Fr => {
            format!("Commande inconnue : {prefix}{command}\nTapez {prefix}help pour l'aide")
        }
        Lang::Pt => {
            format!("Comando desconhecido: {prefix}{command}\nDigite {prefix}help para ajuda")
        }
        Lang::Ar => format!("أمر غير معروف: {prefix}{command}\nاكتب {prefix}help لعرض المساعدة"),
        Lang::Ru => format!("Неизвестная команда: {prefix}{command}\nВведите {prefix}help, чтобы увидеть список команд"),
        Lang::En => {
            format!("Unknown command: {prefix}{command}\nType {prefix}help for available commands")
        }
    }
}

pub fn unknown_command_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "未知命令",
        Lang::ZhTw => "未知命令",
        Lang::Ja => "不明なコマンド",
        Lang::Ko => "알 수 없는 명령",
        Lang::Es => "Comando desconocido",
        Lang::De => "Unbekannter Befehl",
        Lang::Fr => "Commande inconnue",
        Lang::Pt => "Comando desconhecido",
        Lang::Ar => "أمر غير معروف",
        Lang::Ru => "Неизвестная команда",
        Lang::En => "Unknown Command",
    }
}

// ── Session command messages ──

// Folder (/folder)
pub fn folder_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "工作目录",
        Lang::ZhTw => "工作目錄",
        Lang::Ja => "作業フォルダ",
        Lang::Ko => "작업 폴더",
        Lang::Es => "Carpeta de trabajo",
        Lang::De => "Arbeitsordner",
        Lang::Fr => "Dossier de travail",
        Lang::Pt => "Pasta de trabalho",
        Lang::Ar => "مجلد العمل",
        Lang::Ru => "Рабочая папка",
        Lang::En => "Working Folder",
    }
}

pub fn no_folders_found(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "没有找到项目目录。",
        Lang::ZhTw => "沒有找到專案目錄。",
        Lang::Ja => "フォルダが見つかりません。",
        Lang::Ko => "폴더를 찾을 수 없습니다.",
        Lang::Es => "No se encontraron carpetas.",
        Lang::De => "Keine Ordner gefunden.",
        Lang::Fr => "Aucun dossier trouvé.",
        Lang::Pt => "Nenhuma pasta encontrada.",
        Lang::Ar => "لم يتم العثور على مجلدات.",
        Lang::Ru => "Папки не найдены.",
        Lang::En => "No folders found.",
    }
}

pub fn folder_select_hint(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!("回复 {prefix}folder <数字> 选择目录。"),
        Lang::ZhTw => format!("回覆 {prefix}folder <數字> 選擇目錄。"),
        Lang::Ja => format!("{prefix}folder <番号> で選択してください。"),
        Lang::Ko => format!("{prefix}folder <번호>로 선택하세요."),
        Lang::Es => format!("Responde {prefix}folder <número> para seleccionar."),
        Lang::De => format!("Antworte {prefix}folder <Nummer> zur Auswahl."),
        Lang::Fr => format!("Répondez {prefix}folder <numéro> pour sélectionner."),
        Lang::Pt => format!("Responda {prefix}folder <número> para selecionar."),
        Lang::Ar => format!("أجب بـ {prefix}folder <رقم> للاختيار."),
        Lang::Ru => format!("Для выбора ответьте {prefix}folder <номер>."),
        Lang::En => format!("Reply {prefix}folder <number> to select."),
    }
}

pub fn index_starts_from_one(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "序号从 1 开始。",
        Lang::ZhTw => "序號從 1 開始。",
        Lang::Ja => "インデックスは 1 から始まります。",
        Lang::Ko => "인덱스는 1부터 시작합니다.",
        Lang::Es => "El índice empieza desde 1.",
        Lang::De => "Index beginnt bei 1.",
        Lang::Fr => "L'index commence à 1.",
        Lang::Pt => "O índice começa em 1.",
        Lang::Ar => "يبدأ الفهرس من 1.",
        Lang::Ru => "Нумерация начинается с 1.",
        Lang::En => "Index starts from 1.",
    }
}

pub fn folder_index_out_of_range(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!("序号超出范围，请使用 {prefix}folder 查看列表。"),
        Lang::ZhTw => format!("序號超出範圍，請使用 {prefix}folder 查看列表。"),
        Lang::Ja => {
            format!("インデックスが範囲外です。{prefix}folder でリストを確認してください。")
        }
        Lang::Ko => format!("인덱스가 범위를 벗어났습니다. {prefix}folder로 목록을 확인하세요."),
        Lang::Es => format!("Índice fuera de rango. Usa {prefix}folder para ver la lista."),
        Lang::De => {
            format!("Index außerhalb des Bereichs. {prefix}folder verwenden, um aufzulisten.")
        }
        Lang::Fr => format!("Index hors limites. Utilisez {prefix}folder pour lister."),
        Lang::Pt => format!("Índice fora de intervalo. Use {prefix}folder para listar."),
        Lang::Ar => format!("الفهرس خارج النطاق. استخدم {prefix}folder لعرض القائمة."),
        Lang::Ru => format!("Номер вне диапазона. Список: {prefix}folder."),
        Lang::En => format!("Index out of range. Use {prefix}folder to list."),
    }
}

pub fn folder_selected_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "已选择目录",
        Lang::ZhTw => "已選擇目錄",
        Lang::Ja => "フォルダを選択しました",
        Lang::Ko => "폴더 선택됨",
        Lang::Es => "Carpeta seleccionada",
        Lang::De => "Ordner ausgewählt",
        Lang::Fr => "Dossier sélectionné",
        Lang::Pt => "Pasta selecionada",
        Lang::Ar => "تم اختيار المجلد",
        Lang::Ru => "Папка выбрана",
        Lang::En => "Folder Selected",
    }
}

pub fn folder_not_found(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "目录不存在。",
        Lang::ZhTw => "目錄不存在。",
        Lang::Ja => "フォルダが見つかりません。",
        Lang::Ko => "폴더를 찾을 수 없습니다.",
        Lang::Es => "Carpeta no encontrada.",
        Lang::De => "Ordner nicht gefunden.",
        Lang::Fr => "Dossier introuvable.",
        Lang::Pt => "Pasta não encontrada.",
        Lang::Ar => "المجلد غير موجود.",
        Lang::Ru => "Папка не найдена.",
        Lang::En => "Folder not found.",
    }
}

pub fn folder_not_found_with_hint(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!("目录不存在，请使用 {prefix}folder 重新选择。"),
        Lang::ZhTw => format!("目錄不存在，請使用 {prefix}folder 重新選擇。"),
        Lang::Ja => format!("フォルダが見つかりません。{prefix}folder で選択してください。"),
        Lang::Ko => format!("폴더를 찾을 수 없습니다. {prefix}folder로 선택하세요."),
        Lang::Es => format!("Carpeta no encontrada. Usa {prefix}folder para seleccionar."),
        Lang::De => format!("Ordner nicht gefunden. {prefix}folder verwenden, um auszuwählen."),
        Lang::Fr => format!("Dossier introuvable. Utilisez {prefix}folder pour sélectionner."),
        Lang::Pt => format!("Pasta não encontrada. Use {prefix}folder para selecionar."),
        Lang::Ar => format!("المجلد غير موجود. استخدم {prefix}folder للاختيار."),
        Lang::Ru => format!("Папка не найдена. Выберите ее командой {prefix}folder."),
        Lang::En => format!("Folder not found. Use {prefix}folder to select."),
    }
}

pub fn no_folder_selected(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!("未选择工作目录，请先使用 {prefix}folder 选择。"),
        Lang::ZhTw => format!("未選擇工作目錄，請先使用 {prefix}folder 選擇。"),
        Lang::Ja => {
            format!("フォルダが選択されていません。先に {prefix}folder を使用してください。")
        }
        Lang::Ko => format!("폴더가 선택되지 않았습니다. 먼저 {prefix}folder를 사용하세요."),
        Lang::Es => format!("Ninguna carpeta seleccionada. Usa {prefix}folder primero."),
        Lang::De => format!("Kein Ordner ausgewählt. Zuerst {prefix}folder verwenden."),
        Lang::Fr => format!("Aucun dossier sélectionné. Utilisez d'abord {prefix}folder."),
        Lang::Pt => format!("Nenhuma pasta selecionada. Use {prefix}folder primeiro."),
        Lang::Ar => format!("لم يتم اختيار مجلد. استخدم {prefix}folder أولاً."),
        Lang::Ru => format!("Папка не выбрана. Сначала используйте {prefix}folder."),
        Lang::En => format!("No folder selected. Use {prefix}folder first."),
    }
}

// Agent (/agent)
pub fn agent_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "选择 Agent",
        Lang::ZhTw => "選擇 Agent",
        Lang::Ja => "エージェント選択",
        Lang::Ko => "에이전트 선택",
        Lang::Es => "Selección de agente",
        Lang::De => "Agent-Auswahl",
        Lang::Fr => "Sélection d'agent",
        Lang::Pt => "Seleção de agente",
        Lang::Ar => "اختيار الوكيل",
        Lang::Ru => "Выбор агента",
        Lang::En => "Agent Selection",
    }
}

pub fn agent_select_hint(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!("回复 {prefix}agent <数字> 或 {prefix}agent <名称> 选择。"),
        Lang::ZhTw => format!("回覆 {prefix}agent <數字> 或 {prefix}agent <名稱> 選擇。"),
        Lang::Ja => {
            format!("{prefix}agent <番号> または {prefix}agent <名前> で選択してください。")
        }
        Lang::Ko => format!("{prefix}agent <번호> 또는 {prefix}agent <이름>으로 선택하세요."),
        Lang::Es => {
            format!("Responde {prefix}agent <número> o {prefix}agent <nombre> para seleccionar.")
        }
        Lang::De => {
            format!("Antworte {prefix}agent <Nummer> oder {prefix}agent <Name> zur Auswahl.")
        }
        Lang::Fr => {
            format!("Répondez {prefix}agent <numéro> ou {prefix}agent <nom> pour sélectionner.")
        }
        Lang::Pt => {
            format!("Responda {prefix}agent <número> ou {prefix}agent <nome> para selecionar.")
        }
        Lang::Ar => format!("أجب بـ {prefix}agent <رقم> أو {prefix}agent <اسم> للاختيار."),
        Lang::Ru => format!("Для выбора ответьте {prefix}agent <номер> или {prefix}agent <имя>."),
        Lang::En => format!("Reply {prefix}agent <number> or {prefix}agent <name> to select."),
    }
}

pub fn agent_index_out_of_range(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!("序号超出范围，请使用 {prefix}agent 查看列表。"),
        Lang::ZhTw => format!("序號超出範圍，請使用 {prefix}agent 查看列表。"),
        Lang::Ja => format!("インデックスが範囲外です。{prefix}agent でリストを確認してください。"),
        Lang::Ko => format!("인덱스가 범위를 벗어났습니다. {prefix}agent로 목록을 확인하세요."),
        Lang::Es => format!("Índice fuera de rango. Usa {prefix}agent para ver la lista."),
        Lang::De => {
            format!("Index außerhalb des Bereichs. {prefix}agent verwenden, um aufzulisten.")
        }
        Lang::Fr => format!("Index hors limites. Utilisez {prefix}agent pour lister."),
        Lang::Pt => format!("Índice fora de intervalo. Use {prefix}agent para listar."),
        Lang::Ar => format!("الفهرس خارج النطاق. استخدم {prefix}agent لعرض القائمة."),
        Lang::Ru => format!("Номер вне диапазона. Список: {prefix}agent."),
        Lang::En => format!("Index out of range. Use {prefix}agent to list."),
    }
}

pub fn agent_selected_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "已选择 Agent",
        Lang::ZhTw => "已選擇 Agent",
        Lang::Ja => "エージェントを選択しました",
        Lang::Ko => "에이전트 선택됨",
        Lang::Es => "Agente seleccionado",
        Lang::De => "Agent ausgewählt",
        Lang::Fr => "Agent sélectionné",
        Lang::Pt => "Agente selecionado",
        Lang::Ar => "تم اختيار الوكيل",
        Lang::Ru => "Агент выбран",
        Lang::En => "Agent Selected",
    }
}

pub fn unknown_agent_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "未知 Agent: ",
        Lang::ZhTw => "未知 Agent: ",
        Lang::Ja => "不明なエージェント: ",
        Lang::Ko => "알 수 없는 에이전트: ",
        Lang::Es => "Agente desconocido: ",
        Lang::De => "Unbekannter Agent: ",
        Lang::Fr => "Agent inconnu : ",
        Lang::Pt => "Agente desconhecido: ",
        Lang::Ar => "وكيل غير معروف: ",
        Lang::Ru => "Неизвестный агент: ",
        Lang::En => "Unknown agent: ",
    }
}

// Task (/task)
pub fn task_usage(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!("用法: {prefix}task <任务描述>"),
        Lang::ZhTw => format!("用法: {prefix}task <任務描述>"),
        Lang::Ja => format!("使い方: {prefix}task <タスク説明>"),
        Lang::Ko => format!("사용법: {prefix}task <작업 설명>"),
        Lang::Es => format!("Uso: {prefix}task <descripción>"),
        Lang::De => format!("Verwendung: {prefix}task <Beschreibung>"),
        Lang::Fr => format!("Usage : {prefix}task <description>"),
        Lang::Pt => format!("Uso: {prefix}task <descrição>"),
        Lang::Ar => format!("الاستخدام: {prefix}task <الوصف>"),
        Lang::Ru => format!("Использование: {prefix}task <описание>"),
        Lang::En => format!("Usage: {prefix}task <description>"),
    }
}

pub fn no_agent_selected(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!("未选择 Agent，请先使用 {prefix}agent 选择，或在工作目录上设置默认 Agent。"),
        Lang::ZhTw => format!("未選擇 Agent，請先使用 {prefix}agent 選擇，或在工作目錄上設定預設 Agent。"),
        Lang::Ja => format!("エージェントが選択されていません。{prefix}agent で選択するか、フォルダにデフォルトエージェントを設定してください。"),
        Lang::Ko => format!("에이전트가 선택되지 않았습니다. {prefix}agent로 선택하거나 폴더에 기본 에이전트를 설정하세요."),
        Lang::Es => format!("Ningún agente seleccionado. Usa {prefix}agent para elegir uno o define uno por defecto en la carpeta."),
        Lang::De => format!("Kein Agent ausgewählt. {prefix}agent verwenden oder Standard im Ordner festlegen."),
        Lang::Fr => format!("Aucun agent sélectionné. Utilisez {prefix}agent ou définissez un agent par défaut sur le dossier."),
        Lang::Pt => format!("Nenhum agente selecionado. Use {prefix}agent para escolher ou defina um padrão na pasta."),
        Lang::Ar => format!("لم يتم اختيار وكيل. استخدم {prefix}agent لاختيار واحد أو حدد وكيلًا افتراضيًا للمجلد."),
        Lang::Ru => format!("Агент не выбран. Выберите его командой {prefix}agent или задайте агента по умолчанию для папки."),
        Lang::En => format!("No agent selected. Use {prefix}agent to pick one or set a default on the folder."),
    }
}

pub fn failed_to_start_agent_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "启动 Agent 失败: ",
        Lang::ZhTw => "啟動 Agent 失敗: ",
        Lang::Ja => "エージェントの起動に失敗しました: ",
        Lang::Ko => "에이전트 시작 실패: ",
        Lang::Es => "Error al iniciar el agente: ",
        Lang::De => "Agent konnte nicht gestartet werden: ",
        Lang::Fr => "Échec du démarrage de l'agent : ",
        Lang::Pt => "Falha ao iniciar o agente: ",
        Lang::Ar => "فشل بدء الوكيل: ",
        Lang::Ru => "Не удалось запустить агента: ",
        Lang::En => "Failed to start agent: ",
    }
}

pub fn task_started_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "任务已启动",
        Lang::ZhTw => "任務已啟動",
        Lang::Ja => "タスク開始",
        Lang::Ko => "작업 시작됨",
        Lang::Es => "Tarea iniciada",
        Lang::De => "Aufgabe gestartet",
        Lang::Fr => "Tâche démarrée",
        Lang::Pt => "Tarefa iniciada",
        Lang::Ar => "تم بدء المهمة",
        Lang::Ru => "Задача запущена",
        Lang::En => "Task Started",
    }
}

// Sessions (/sessions)
pub fn sessions_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "会话列表",
        Lang::ZhTw => "對話列表",
        Lang::Ja => "セッション一覧",
        Lang::Ko => "세션 목록",
        Lang::Es => "Sesiones",
        Lang::De => "Sitzungen",
        Lang::Fr => "Sessions",
        Lang::Pt => "Sessões",
        Lang::Ar => "الجلسات",
        Lang::Ru => "Сессии",
        Lang::En => "Sessions",
    }
}

pub fn no_active_sessions_in_folder(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "当前目录没有进行中的会话。",
        Lang::ZhTw => "當前目錄沒有進行中的對話。",
        Lang::Ja => "このフォルダにアクティブなセッションはありません。",
        Lang::Ko => "이 폴더에 활성 세션이 없습니다.",
        Lang::Es => "No hay sesiones activas en esta carpeta.",
        Lang::De => "Keine aktiven Sitzungen in diesem Ordner.",
        Lang::Fr => "Aucune session active dans ce dossier.",
        Lang::Pt => "Nenhuma sessão ativa nesta pasta.",
        Lang::Ar => "لا توجد جلسات نشطة في هذا المجلد.",
        Lang::Ru => "В этой папке нет активных сессий.",
        Lang::En => "No active sessions in this folder.",
    }
}

pub fn sessions_resume_hint(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!("回复 {prefix}resume <会话ID> 继续会话。"),
        Lang::ZhTw => format!("回覆 {prefix}resume <對話ID> 繼續對話。"),
        Lang::Ja => format!("{prefix}resume <ID> で続行してください。"),
        Lang::Ko => format!("{prefix}resume <ID>로 계속하세요."),
        Lang::Es => format!("Responde {prefix}resume <id> para continuar."),
        Lang::De => format!("Antworte {prefix}resume <ID> zum Fortfahren."),
        Lang::Fr => format!("Répondez {prefix}resume <id> pour continuer."),
        Lang::Pt => format!("Responda {prefix}resume <id> para continuar."),
        Lang::Ar => format!("أجب بـ {prefix}resume <المعرف> للاستمرار."),
        Lang::Ru => format!("Чтобы продолжить, ответьте {prefix}resume <id>."),
        Lang::En => format!("Reply {prefix}resume <id> to continue."),
    }
}

// Resume (/resume)
pub fn conversation_not_found(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "会话不存在。",
        Lang::ZhTw => "對話不存在。",
        Lang::Ja => "会話が見つかりません。",
        Lang::Ko => "대화를 찾을 수 없습니다.",
        Lang::Es => "Conversación no encontrada.",
        Lang::De => "Konversation nicht gefunden.",
        Lang::Fr => "Conversation introuvable.",
        Lang::Pt => "Conversa não encontrada.",
        Lang::Ar => "المحادثة غير موجودة.",
        Lang::Ru => "Разговор не найден.",
        Lang::En => "Conversation not found.",
    }
}

/// Shown when a message goes to a conversation another chat drives now: the
/// answer would reach that one. `/resume` brings it back here.
pub fn conversation_in_another_chat(lang: Lang, prefix: &str, id: i32) -> String {
    match lang {
        Lang::ZhCn => format!(
            "消息未发送：会话 #{id} 正在另一个聊天中使用。回复 {prefix}resume {id} 可在这里继续。"
        ),
        Lang::ZhTw => format!(
            "訊息未發送：對話 #{id} 正在另一個聊天中使用。回覆 {prefix}resume {id} 可在這裡繼續。"
        ),
        Lang::Ja => format!(
            "メッセージは送信されませんでした。会話 #{id} は別のチャットで使用中です。\
             ここで続けるには {prefix}resume {id} と返信してください。"
        ),
        Lang::Ko => format!(
            "메시지를 보내지 않았습니다. 대화 #{id}은(는) 다른 채팅에서 사용 중입니다. \
             여기서 계속하려면 {prefix}resume {id}로 답하세요."
        ),
        Lang::Es => format!(
            "Mensaje no enviado: la conversación #{id} está en uso en otro chat. \
             Responde {prefix}resume {id} para continuarla aquí."
        ),
        Lang::De => format!(
            "Nachricht nicht gesendet: Die Konversation #{id} wird gerade in einem anderen Chat \
             verwendet. Antworte {prefix}resume {id}, um sie hier fortzusetzen."
        ),
        Lang::Fr => format!(
            "Message non envoyé : la conversation #{id} est utilisée dans un autre chat. \
             Répondez {prefix}resume {id} pour la continuer ici."
        ),
        Lang::Pt => format!(
            "Mensagem não enviada: a conversa #{id} está em uso em outro chat. \
             Responda {prefix}resume {id} para continuá-la aqui."
        ),
        Lang::Ar => format!(
            "لم تُرسل الرسالة: المحادثة #{id} قيد الاستخدام في دردشة أخرى. \
             أجب بـ {prefix}resume {id} للمتابعة هنا."
        ),
        Lang::Ru => format!("Сообщение не отправлено: разговор #{id} используется в другом чате. Ответьте {prefix}resume {id}, чтобы продолжить его здесь."),
        Lang::En => format!(
            "Message not sent: conversation #{id} is in use in another chat. \
             Reply {prefix}resume {id} to continue it here."
        ),
    }
}

pub fn session_resumed_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "会话已恢复",
        Lang::ZhTw => "對話已恢復",
        Lang::Ja => "セッション再開",
        Lang::Ko => "세션 재개됨",
        Lang::Es => "Sesión reanudada",
        Lang::De => "Sitzung fortgesetzt",
        Lang::Fr => "Session reprise",
        Lang::Pt => "Sessão retomada",
        Lang::Ar => "تم استئناف الجلسة",
        Lang::Ru => "Сессия возобновлена",
        Lang::En => "Session Resumed",
    }
}

pub fn no_conversations_found(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "暂无会话记录。",
        Lang::ZhTw => "暫無對話記錄。",
        Lang::Ja => "会話記録がありません。",
        Lang::Ko => "대화 기록이 없습니다.",
        Lang::Es => "No hay conversaciones.",
        Lang::De => "Keine Konversationen vorhanden.",
        Lang::Fr => "Aucune conversation trouvée.",
        Lang::Pt => "Nenhuma conversa encontrada.",
        Lang::Ar => "لا توجد محادثات.",
        Lang::Ru => "Разговоры не найдены.",
        Lang::En => "No conversations found.",
    }
}

pub fn recent_conversations_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "最近会话",
        Lang::ZhTw => "最近對話",
        Lang::Ja => "最近の会話",
        Lang::Ko => "최근 대화",
        Lang::Es => "Conversaciones recientes",
        Lang::De => "Letzte Konversationen",
        Lang::Fr => "Conversations récentes",
        Lang::Pt => "Conversas recentes",
        Lang::Ar => "المحادثات الأخيرة",
        Lang::Ru => "Недавние разговоры",
        Lang::En => "Recent Conversations",
    }
}

pub fn recent_resume_hint(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!("回复 {prefix}resume <会话ID> 恢复会话。"),
        Lang::ZhTw => format!("回覆 {prefix}resume <對話ID> 恢復對話。"),
        Lang::Ja => format!("{prefix}resume <ID> でセッションを再開してください。"),
        Lang::Ko => format!("{prefix}resume <ID>로 세션을 재개하세요."),
        Lang::Es => format!("Responde {prefix}resume <id> para reanudar una sesión."),
        Lang::De => format!("Antworte {prefix}resume <ID> zum Fortsetzen einer Sitzung."),
        Lang::Fr => format!("Répondez {prefix}resume <id> pour reprendre une session."),
        Lang::Pt => format!("Responda {prefix}resume <id> para retomar uma sessão."),
        Lang::Ar => format!("أجب بـ {prefix}resume <المعرف> لاستئناف الجلسة."),
        Lang::Ru => format!("Чтобы возобновить сессию, ответьте {prefix}resume <id>."),
        Lang::En => format!("Reply {prefix}resume <id> to resume a session."),
    }
}

// Cancel (/cancel)
pub fn no_active_session_to_cancel(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "没有进行中的任务可取消。",
        Lang::ZhTw => "沒有進行中的任務可取消。",
        Lang::Ja => "キャンセルできるアクティブなセッションはありません。",
        Lang::Ko => "취소할 활성 세션이 없습니다.",
        Lang::Es => "No hay sesión activa para cancelar.",
        Lang::De => "Keine aktive Sitzung zum Abbrechen.",
        Lang::Fr => "Aucune session active à annuler.",
        Lang::Pt => "Nenhuma sessão ativa para cancelar.",
        Lang::Ar => "لا توجد جلسة نشطة للإلغاء.",
        Lang::Ru => "Нет активной сессии для отмены.",
        Lang::En => "No active session to cancel.",
    }
}

pub fn task_cancelled_body(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "当前任务已取消。",
        Lang::ZhTw => "當前任務已取消。",
        Lang::Ja => "現在のタスクをキャンセルしました。",
        Lang::Ko => "현재 작업이 취소되었습니다.",
        Lang::Es => "La tarea actual ha sido cancelada.",
        Lang::De => "Aktuelle Aufgabe wurde abgebrochen.",
        Lang::Fr => "La tâche en cours a été annulée.",
        Lang::Pt => "A tarefa atual foi cancelada.",
        Lang::Ar => "تم إلغاء المهمة الحالية.",
        Lang::Ru => "Текущая задача отменена.",
        Lang::En => "Current task has been cancelled.",
    }
}

pub fn task_cancelled_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "任务已取消",
        Lang::ZhTw => "任務已取消",
        Lang::Ja => "タスクをキャンセルしました",
        Lang::Ko => "작업 취소됨",
        Lang::Es => "Tarea cancelada",
        Lang::De => "Aufgabe abgebrochen",
        Lang::Fr => "Tâche annulée",
        Lang::Pt => "Tarefa cancelada",
        Lang::Ar => "تم إلغاء المهمة",
        Lang::Ru => "Задача отменена",
        Lang::En => "Task Cancelled",
    }
}

// Permission (/approve, /deny)
pub fn no_active_session(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "没有活跃的会话。",
        Lang::ZhTw => "沒有活躍的對話。",
        Lang::Ja => "アクティブなセッションがありません。",
        Lang::Ko => "활성 세션이 없습니다.",
        Lang::Es => "No hay sesión activa.",
        Lang::De => "Keine aktive Sitzung.",
        Lang::Fr => "Aucune session active.",
        Lang::Pt => "Nenhuma sessão ativa.",
        Lang::Ar => "لا توجد جلسة نشطة.",
        Lang::Ru => "Нет активной сессии.",
        Lang::En => "No active session.",
    }
}

pub fn no_active_session_found(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "未找到活跃的会话。",
        Lang::ZhTw => "未找到活躍的對話。",
        Lang::Ja => "アクティブなセッションが見つかりません。",
        Lang::Ko => "활성 세션을 찾을 수 없습니다.",
        Lang::Es => "No se encontró sesión activa.",
        Lang::De => "Keine aktive Sitzung gefunden.",
        Lang::Fr => "Aucune session active trouvée.",
        Lang::Pt => "Nenhuma sessão ativa encontrada.",
        Lang::Ar => "لم يتم العثور على جلسة نشطة.",
        Lang::Ru => "Активная сессия не найдена.",
        Lang::En => "No active session found.",
    }
}

pub fn no_pending_permission(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "没有待处理的权限请求。",
        Lang::ZhTw => "沒有待處理的權限請求。",
        Lang::Ja => "保留中の権限要求はありません。",
        Lang::Ko => "대기 중인 권한 요청이 없습니다.",
        Lang::Es => "No hay solicitudes de permiso pendientes.",
        Lang::De => "Keine ausstehende Berechtigungsanfrage.",
        Lang::Fr => "Aucune demande d'autorisation en attente.",
        Lang::Pt => "Nenhuma solicitação de permissão pendente.",
        Lang::Ar => "لا توجد طلبات أذونات معلقة.",
        Lang::Ru => "Нет ожидающих запросов разрешения.",
        Lang::En => "No pending permission request.",
    }
}

pub fn no_allow_once_option(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "这个请求没有「只允许这一次」的选项，聊天里不会替你永久放行。请在 Codeg 中处理。",
        Lang::ZhTw => "這個請求沒有「只允許這一次」的選項，聊天裡不會替你永久放行。請在 Codeg 中處理。",
        Lang::Ja => "このリクエストには「今回のみ許可」の選択肢がなく、チャットから恒久的に許可することはしません。Codeg で応答してください。",
        Lang::Ko => "이 요청에는 '이번만 허용' 옵션이 없으며, 채팅에서는 영구 허용을 하지 않습니다. Codeg에서 처리하세요.",
        Lang::Es => "Esta solicitud no ofrece permitir solo esta vez, y desde el chat no se concede un permiso permanente. Respóndela en Codeg.",
        Lang::De => "Diese Anfrage bietet kein einmaliges Erlauben, und aus dem Chat wird keine dauerhafte Erlaubnis erteilt. Bitte in Codeg beantworten.",
        Lang::Fr => "Cette demande ne propose pas d'autoriser une seule fois, et le chat n'accorde pas d'autorisation permanente. Répondez-y dans Codeg.",
        Lang::Pt => "Esta solicitação não oferece permitir só desta vez, e pelo chat não se concede permissão permanente. Responda no Codeg.",
        Lang::Ar => "لا يتضمن هذا الطلب خيار السماح لمرة واحدة، ولا تمنح الدردشة إذنًا دائمًا. يرجى الرد عليه في Codeg.",
        Lang::Ru => "В этом запросе нет варианта разового разрешения, а через чат постоянное разрешение не выдается. Ответьте на запрос в Codeg.",
        Lang::En => "This request has no allow-once option, and chat won't grant a standing permission. Answer it in Codeg.",
    }
}

pub fn no_reject_once_option(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "这个请求没有「只拒绝这一次」的选项，聊天里不会替你设永久规则。请在 Codeg 中处理。",
        Lang::ZhTw => "這個請求沒有「只拒絕這一次」的選項，聊天裡不會替你設永久規則。請在 Codeg 中處理。",
        Lang::Ja => "このリクエストには「今回のみ拒否」の選択肢がなく、チャットから恒久的なルールは設定しません。Codeg で応答してください。",
        Lang::Ko => "이 요청에는 '이번만 거부' 옵션이 없으며, 채팅에서는 영구 규칙을 만들지 않습니다. Codeg에서 처리하세요.",
        Lang::Es => "Esta solicitud no ofrece rechazar solo esta vez, y desde el chat no se crea una regla permanente. Respóndela en Codeg.",
        Lang::De => "Diese Anfrage bietet kein einmaliges Ablehnen, und aus dem Chat wird keine dauerhafte Regel angelegt. Bitte in Codeg beantworten.",
        Lang::Fr => "Cette demande ne propose pas de refuser une seule fois, et le chat ne crée pas de règle permanente. Répondez-y dans Codeg.",
        Lang::Pt => "Esta solicitação não oferece recusar só desta vez, e pelo chat não se cria regra permanente. Responda no Codeg.",
        Lang::Ar => "لا يتضمن هذا الطلب خيار الرفض لمرة واحدة، ولا تنشئ الدردشة قاعدة دائمة. يرجى الرد عليه في Codeg.",
        Lang::Ru => "В этом запросе нет варианта разового отклонения, а через чат постоянное правило не задается. Ответьте на запрос в Codeg.",
        Lang::En => "This request has no reject-once option, and chat won't set a standing rule. Answer it in Codeg.",
    }
}

pub fn failed_permission_response_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "权限响应失败: ",
        Lang::ZhTw => "權限回應失敗: ",
        Lang::Ja => "権限応答に失敗しました: ",
        Lang::Ko => "권한 응답 실패: ",
        Lang::Es => "Error al responder al permiso: ",
        Lang::De => "Berechtigungsantwort fehlgeschlagen: ",
        Lang::Fr => "Échec de la réponse à l'autorisation : ",
        Lang::Pt => "Falha ao responder à permissão: ",
        Lang::Ar => "فشل الاستجابة للإذن: ",
        Lang::Ru => "Не удалось ответить на запрос разрешения: ",
        Lang::En => "Failed to respond to permission: ",
    }
}

pub fn approved_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "已批准",
        Lang::ZhTw => "已批准",
        Lang::Ja => "承認済み",
        Lang::Ko => "승인됨",
        Lang::Es => "Aprobado",
        Lang::De => "Genehmigt",
        Lang::Fr => "Approuvé",
        Lang::Pt => "Aprovado",
        Lang::Ar => "تمت الموافقة",
        Lang::Ru => "Разрешено",
        Lang::En => "Approved",
    }
}

pub fn denied_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "已拒绝",
        Lang::ZhTw => "已拒絕",
        Lang::Ja => "拒否",
        Lang::Ko => "거부됨",
        Lang::Es => "Denegado",
        Lang::De => "Abgelehnt",
        Lang::Fr => "Refusé",
        Lang::Pt => "Negado",
        Lang::Ar => "تم الرفض",
        Lang::Ru => "Отклонено",
        Lang::En => "Denied",
    }
}

pub fn auto_approve_enabled(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "已启用自动批准。",
        Lang::ZhTw => "已啟用自動批准。",
        Lang::Ja => "このセッションで自動承認を有効にしました。",
        Lang::Ko => "이 세션에 자동 승인을 활성화했습니다.",
        Lang::Es => "Aprobación automática activada para esta sesión.",
        Lang::De => "Automatische Genehmigung für diese Sitzung aktiviert.",
        Lang::Fr => "Approbation automatique activée pour cette session.",
        Lang::Pt => "Aprovação automática ativada para esta sessão.",
        Lang::Ar => "تم تفعيل الموافقة التلقائية لهذه الجلسة.",
        Lang::Ru => "Автоматическое разрешение включено для этой сессии.",
        Lang::En => "Auto-approve enabled for this session.",
    }
}

pub fn permission_response_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "权限响应",
        Lang::ZhTw => "權限回應",
        Lang::Ja => "権限応答",
        Lang::Ko => "권한 응답",
        Lang::Es => "Respuesta de permiso",
        Lang::De => "Berechtigungsantwort",
        Lang::Fr => "Réponse d'autorisation",
        Lang::Pt => "Resposta de permissão",
        Lang::Ar => "استجابة الإذن",
        Lang::Ru => "Ответ на запрос разрешения",
        Lang::En => "Permission Response",
    }
}

// Follow-up
pub fn no_active_session_use_task(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn => format!("没有活跃的会话，请使用 {prefix}task 开始新任务。"),
        Lang::ZhTw => format!("沒有活躍的對話，請使用 {prefix}task 開始新任務。"),
        Lang::Ja => {
            format!("アクティブなセッションがありません。{prefix}task で開始してください。")
        }
        Lang::Ko => format!("활성 세션이 없습니다. {prefix}task로 시작하세요."),
        Lang::Es => format!("No hay sesión activa. Usa {prefix}task para iniciar una."),
        Lang::De => format!("Keine aktive Sitzung. {prefix}task zum Starten verwenden."),
        Lang::Fr => format!("Aucune session active. Utilisez {prefix}task pour en démarrer une."),
        Lang::Pt => format!("Nenhuma sessão ativa. Use {prefix}task para iniciar uma."),
        Lang::Ar => format!("لا توجد جلسة نشطة. استخدم {prefix}task لبدء واحدة."),
        Lang::Ru => format!("Нет активной сессии. Начните ее командой {prefix}task."),
        Lang::En => format!("No active session. Use {prefix}task to start one."),
    }
}

pub fn failed_to_send_message_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "发送消息失败: ",
        Lang::ZhTw => "發送訊息失敗: ",
        Lang::Ja => "メッセージの送信に失敗しました: ",
        Lang::Ko => "메시지 전송 실패: ",
        Lang::Es => "Error al enviar el mensaje: ",
        Lang::De => "Nachricht konnte nicht gesendet werden: ",
        Lang::Fr => "Échec de l'envoi du message : ",
        Lang::Pt => "Falha ao enviar mensagem: ",
        Lang::Ar => "فشل إرسال الرسالة: ",
        Lang::Ru => "Не удалось отправить сообщение: ",
        Lang::En => "Failed to send message: ",
    }
}

pub fn message_sent(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "消息已发送。",
        Lang::ZhTw => "訊息已發送。",
        Lang::Ja => "メッセージを送信しました。",
        Lang::Ko => "메시지를 보냈습니다.",
        Lang::Es => "Mensaje enviado.",
        Lang::De => "Nachricht gesendet.",
        Lang::Fr => "Message envoyé.",
        Lang::Pt => "Mensagem enviada.",
        Lang::Ar => "تم إرسال الرسالة.",
        Lang::Ru => "Сообщение отправлено.",
        Lang::En => "Message sent.",
    }
}

/// Shown when a prompt is rejected because the agent is still processing the
/// previous turn. Transient — the session stays alive; the user retries.
pub fn agent_busy_retry(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "智能体正在处理上一条消息，请稍后再发送。",
        Lang::ZhTw => "智慧代理正在處理上一則訊息，請稍後再發送。",
        Lang::Ja => "エージェントが前のメッセージを処理中です。少し待ってから再送信してください。",
        Lang::Ko => "에이전트가 이전 메시지를 처리 중입니다. 잠시 후 다시 보내 주세요.",
        Lang::Es => {
            "El agente sigue procesando el mensaje anterior; vuelve a enviarlo en un momento."
        }
        Lang::De => {
            "Der Agent verarbeitet noch die vorherige Nachricht – bitte gleich erneut senden."
        }
        Lang::Fr => "L'agent traite encore le message précédent ; renvoyez-le dans un instant.",
        Lang::Pt => {
            "O agente ainda está processando a mensagem anterior; envie novamente em instantes."
        }
        Lang::Ar => "لا يزال الوكيل يعالج الرسالة السابقة، يرجى إعادة الإرسال بعد قليل.",
        Lang::Ru => "Агент еще обрабатывает предыдущее сообщение. Отправьте снова чуть позже.",
        Lang::En => {
            "The agent is still processing the previous message — please send again in a moment."
        }
    }
}

/// Shown when an extension refused a message before it was sent (plan §7.3,
/// admission step 4), followed by the extension's reason. Nothing changed —
/// the session stays alive; the user may send something else.
pub fn prompt_denied_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "消息未发送，被扩展拒绝: ",
        Lang::ZhTw => "訊息未發送，被擴充功能拒絕: ",
        Lang::Ja => "拡張機能によりメッセージが拒否され、送信されませんでした: ",
        Lang::Ko => "확장 프로그램이 메시지를 거부하여 보내지 않았습니다: ",
        Lang::Es => "Una extensión rechazó el mensaje y no se envió: ",
        Lang::De => "Eine Erweiterung hat die Nachricht abgelehnt, sie wurde nicht gesendet: ",
        Lang::Fr => "Une extension a refusé le message, il n'a pas été envoyé : ",
        Lang::Pt => "Uma extensão recusou a mensagem e ela não foi enviada: ",
        Lang::Ar => "رفضت إضافة الرسالة ولم يتم إرسالها: ",
        Lang::Ru => "Расширение отклонило сообщение, поэтому оно не отправлено: ",
        Lang::En => "An extension refused the message, so it was not sent: ",
    }
}

/// Shown when a task's initial prompt arrives while another turn is already in
/// flight on the same (shared) connection. Unlike `agent_busy_retry`, the user
/// does NOT need to resend — the kickoff is deferred and runs automatically
/// once the current turn finishes.
pub fn task_deferred_busy(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "智能体正忙，任务将在当前回合结束后自动开始。",
        Lang::ZhTw => "智慧代理忙碌中，任務將在目前回合結束後自動開始。",
        Lang::Ja => "エージェントがビジー状態です。現在のターンが終了すると、タスクが自動的に開始されます。",
        Lang::Ko => "에이전트가 사용 중입니다. 현재 턴이 끝나면 작업이 자동으로 시작됩니다.",
        Lang::Es => "El agente está ocupado; la tarea comenzará automáticamente cuando finalice el turno actual.",
        Lang::De => "Der Agent ist beschäftigt; die Aufgabe startet automatisch, sobald der aktuelle Zug endet.",
        Lang::Fr => "L'agent est occupé ; la tâche démarrera automatiquement à la fin du tour en cours.",
        Lang::Pt => "O agente está ocupado; a tarefa começará automaticamente quando o turno atual terminar.",
        Lang::Ar => "الوكيل مشغول؛ ستبدأ المهمة تلقائيًا عند انتهاء الجولة الحالية.",
        Lang::Ru => "Агент занят. Ваша задача запустится автоматически, когда завершится текущий ход.",
        Lang::En => {
            "The agent is busy — your task will start automatically once the current turn finishes."
        }
    }
}

// Internal error labels
pub fn failed_to_list_folders_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "列出目录失败: ",
        Lang::ZhTw => "列出目錄失敗: ",
        Lang::Ja => "フォルダ一覧の取得に失敗しました: ",
        Lang::Ko => "폴더 목록 조회 실패: ",
        Lang::Es => "Error al listar carpetas: ",
        Lang::De => "Auflisten der Ordner fehlgeschlagen: ",
        Lang::Fr => "Échec de la liste des dossiers : ",
        Lang::Pt => "Falha ao listar pastas: ",
        Lang::Ar => "فشل عرض المجلدات: ",
        Lang::Ru => "Не удалось получить список папок: ",
        Lang::En => "Failed to list folders: ",
    }
}

pub fn failed_to_add_folder_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "添加目录失败: ",
        Lang::ZhTw => "新增目錄失敗: ",
        Lang::Ja => "フォルダの追加に失敗しました: ",
        Lang::Ko => "폴더 추가 실패: ",
        Lang::Es => "Error al agregar carpeta: ",
        Lang::De => "Ordner konnte nicht hinzugefügt werden: ",
        Lang::Fr => "Échec de l'ajout du dossier : ",
        Lang::Pt => "Falha ao adicionar pasta: ",
        Lang::Ar => "فشل إضافة المجلد: ",
        Lang::Ru => "Не удалось добавить папку: ",
        Lang::En => "Failed to add folder: ",
    }
}

pub fn failed_to_load_context_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "加载上下文失败: ",
        Lang::ZhTw => "載入上下文失敗: ",
        Lang::Ja => "コンテキストの読み込みに失敗しました: ",
        Lang::Ko => "컨텍스트 로드 실패: ",
        Lang::Es => "Error al cargar contexto: ",
        Lang::De => "Kontext konnte nicht geladen werden: ",
        Lang::Fr => "Échec du chargement du contexte : ",
        Lang::Pt => "Falha ao carregar contexto: ",
        Lang::Ar => "فشل تحميل السياق: ",
        Lang::Ru => "Не удалось загрузить контекст: ",
        Lang::En => "Failed to load context: ",
    }
}

pub fn failed_to_create_conversation_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "创建会话失败: ",
        Lang::ZhTw => "建立對話失敗: ",
        Lang::Ja => "会話の作成に失敗しました: ",
        Lang::Ko => "대화 생성 실패: ",
        Lang::Es => "Error al crear conversación: ",
        Lang::De => "Konversation konnte nicht erstellt werden: ",
        Lang::Fr => "Échec de la création de la conversation : ",
        Lang::Pt => "Falha ao criar conversa: ",
        Lang::Ar => "فشل إنشاء المحادثة: ",
        Lang::Ru => "Не удалось создать разговор: ",
        Lang::En => "Failed to create conversation: ",
    }
}

pub fn failed_to_list_sessions_label(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "列出会话失败: ",
        Lang::ZhTw => "列出對話失敗: ",
        Lang::Ja => "セッション一覧の取得に失敗しました: ",
        Lang::Ko => "세션 목록 조회 실패: ",
        Lang::Es => "Error al listar sesiones: ",
        Lang::De => "Auflisten der Sitzungen fehlgeschlagen: ",
        Lang::Fr => "Échec de la liste des sessions : ",
        Lang::Pt => "Falha ao listar sessões: ",
        Lang::Ar => "فشل عرض الجلسات: ",
        Lang::Ru => "Не удалось получить список сессий: ",
        Lang::En => "Failed to list sessions: ",
    }
}

// ── Session progress messages ──

pub fn agent_responding(lang: Lang, agent_label: &str) -> String {
    match lang {
        Lang::ZhCn => format!("{agent_label} 正在响应中..."),
        Lang::ZhTw => format!("{agent_label} 正在回應中..."),
        Lang::Ja => format!("{agent_label} が応答中..."),
        Lang::Ko => format!("{agent_label} 응답 중..."),
        Lang::Es => format!("{agent_label} respondiendo..."),
        Lang::De => format!("{agent_label} antwortet..."),
        Lang::Fr => format!("{agent_label} en cours de réponse..."),
        Lang::Pt => format!("{agent_label} respondendo..."),
        // FSI/PDI (U+2068/U+2069) isolate Latin agent name inside the Arabic RTL run so
        // bidi reordering stays predictable across Telegram/Lark/WeiXin clients.
        Lang::Ar => format!("\u{2068}{agent_label}\u{2069} يستجيب..."),
        Lang::Ru => format!("{agent_label} отвечает..."),
        Lang::En => format!("{agent_label} is responding..."),
    }
}

// ── A conversation that waits ──

pub fn agent_paused_title(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "已暂停",
        Lang::ZhTw => "已暫停",
        Lang::Ja => "一時停止中",
        Lang::Ko => "일시 중지됨",
        Lang::Es => "En pausa",
        Lang::De => "Pausiert",
        Lang::Fr => "En pause",
        Lang::Pt => "Em pausa",
        Lang::Ar => "متوقف مؤقتًا",
        Lang::Ru => "Приостановлено",
        Lang::En => "Paused",
    }
}

/// A conversation that stopped at its limit goes on by itself at `time`.
pub fn waits_for_the_limit(lang: Lang, time: &str) -> String {
    match lang {
        Lang::ZhCn => format!("等待额度，{time} 继续。发一条消息可以现在就继续。"),
        Lang::ZhTw => format!("等待額度，{time} 繼續。傳一則訊息可以現在就繼續。"),
        Lang::Ja => format!(
            "使用量の上限のリセット待ちです。{time} に続行します。\
             メッセージを送ると、今すぐ続けます。"
        ),
        Lang::Ko => format!(
            "사용 한도 초기화 대기 중이며 {time}에 계속합니다. \
             메시지를 보내면 바로 계속합니다."
        ),
        Lang::Es => format!(
            "Esperando el límite de uso, continúa: {time}. \
             Envía un mensaje para continuar ahora."
        ),
        Lang::De => format!(
            "Wartet auf das Nutzungslimit, weiter: {time}. \
             Mit einer Nachricht geht es sofort weiter."
        ),
        Lang::Fr => format!(
            "En attente de la limite d’utilisation, reprise : {time}. \
             Envoyez un message pour continuer maintenant."
        ),
        Lang::Pt => format!(
            "Aguardando o limite de uso, continua: {time}. \
             Envie uma mensagem para continuar agora."
        ),
        Lang::Ar => format!(
            "في انتظار حد الاستخدام، المتابعة {time}. \
             أرسل رسالة للمتابعة الآن."
        ),
        Lang::Ru => format!("Ожидание лимита запросов, продолжение: {time}. Отправьте сообщение, чтобы продолжить сейчас."),
        Lang::En => format!(
            "Waiting for the usage limit, continues {time}. \
             Send a message to continue now."
        ),
    }
}

/// A conversation that stopped asks on its card in the app.
pub fn asks_how_to_go_on(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "请在 Codeg 里选择怎么继续，或者发一条消息现在就继续。",
        Lang::ZhTw => "請在 Codeg 裡選擇怎麼繼續，或者傳一則訊息現在就繼續。",
        Lang::Ja => "Codeg で続け方を選んでください。メッセージを送ると、今すぐ続けます。",
        Lang::Ko => "Codeg에서 계속할 방법을 선택하거나, 메시지를 보내 바로 계속하세요.",
        Lang::Es => "Elige en Codeg cómo continuar, o envía un mensaje para continuar ahora.",
        Lang::De => {
            "Wähle in Codeg, wie es weitergeht. Mit einer Nachricht geht es sofort weiter."
        }
        Lang::Fr => {
            "Choisissez dans Codeg comment continuer, ou envoyez un message pour continuer \
             maintenant."
        }
        Lang::Pt => "Escolha no Codeg como continuar, ou envie uma mensagem para continuar agora.",
        Lang::Ar => "اختر في Codeg كيفية المتابعة، أو أرسل رسالة للمتابعة الآن.",
        Lang::Ru => {
            "Выберите в Codeg, как продолжить, или отправьте сообщение, чтобы продолжить сейчас."
        }
        Lang::En => "Choose in Codeg how to continue, or send a message to continue now.",
    }
}

// ── No connection to start on ──

/// The interface's words for a session that finds no connection
/// (`SourceNeeded` in `src/i18n/messages`).
struct NoSourceWords {
    none: &'static str,
    all_off: &'static str,
    not_in_folder: &'static str,
    signed_out: &'static str,
    all_out: &'static str,
    back_at: &'static str,
    unusable: &'static str,
    ask: &'static str,
    removed: &'static str,
    turned_off: &'static str,
    not_here: &'static str,
    gone: &'static str,
}

fn no_source_words(lang: Lang) -> NoSourceWords {
    match lang {
        Lang::ZhCn => NoSourceWords {
            none: "{agent} 还没有接入方式",
            all_off: "{agent} 的接入方式都已关闭",
            not_in_folder: "此文件夹没有可用的 {agent} 接入方式",
            signed_out: "{agent} 需要重新登录",
            all_out: "{agent} 的接入方式额度都用完了",
            back_at: "{name} 最早恢复：{time}",
            unusable: "{agent} 现在没有可用的接入方式",
            ask: "{name} 没有开自动使用",
            removed: "「{name}」已移除",
            turned_off: "「{name}」已关闭",
            not_here: "此文件夹不使用「{name}」",
            gone: "「{name}」现在用不了",
        },
        Lang::ZhTw => NoSourceWords {
            none: "{agent} 還沒有接入方式",
            all_off: "{agent} 的接入方式都已關閉",
            not_in_folder: "此資料夾沒有可用的 {agent} 接入方式",
            signed_out: "{agent} 需要重新登入",
            all_out: "{agent} 的接入方式額度都用完了",
            back_at: "{name} 最早恢復：{time}",
            unusable: "{agent} 現在沒有可用的接入方式",
            ask: "{name} 沒有開啟自動使用",
            removed: "「{name}」已移除",
            turned_off: "「{name}」已關閉",
            not_here: "此資料夾不使用「{name}」",
            gone: "「{name}」現在無法使用",
        },
        Lang::Ja => NoSourceWords {
            none: "{agent} にはまだ接続がありません",
            all_off: "{agent} の接続はすべてオフです",
            not_in_folder: "このフォルダーで使える {agent} の接続がありません",
            signed_out: "{agent} に再度サインインが必要です",
            all_out: "{agent} の接続はすべて使い切っています",
            back_at: "最初に戻るのは {name}：{time}",
            unusable: "{agent} に今使える接続がありません",
            ask: "{name} は自動では使われません",
            removed: "「{name}」は削除されました",
            turned_off: "「{name}」はオフです",
            not_here: "このフォルダーでは「{name}」を使いません",
            gone: "「{name}」は今使えません",
        },
        Lang::Ko => NoSourceWords {
            none: "{agent}에 아직 연결이 없습니다",
            all_off: "{agent}의 연결이 모두 꺼져 있습니다",
            not_in_folder: "이 폴더에서 사용할 수 있는 {agent} 연결이 없습니다",
            signed_out: "{agent}에 다시 로그인해야 합니다",
            all_out: "{agent}의 연결을 모두 사용했습니다",
            back_at: "{name}이(가) 가장 먼저 돌아옵니다: {time}",
            unusable: "지금 사용할 수 있는 {agent} 연결이 없습니다",
            ask: "{name}은(는) 자동으로 사용되지 않습니다",
            removed: "“{name}”이(가) 제거되었습니다",
            turned_off: "“{name}”이(가) 꺼져 있습니다",
            not_here: "이 폴더에서는 “{name}”을(를) 사용하지 않습니다",
            gone: "지금은 “{name}”을(를) 사용할 수 없습니다",
        },
        Lang::Es => NoSourceWords {
            none: "{agent} aún no tiene ninguna conexión",
            all_off: "Todas las conexiones de {agent} están desactivadas",
            not_in_folder: "Esta carpeta no tiene ninguna conexión de {agent} que se pueda usar",
            signed_out: "{agent} necesita que vuelvas a iniciar sesión",
            all_out: "Se ha agotado todo lo que podía usar {agent}",
            back_at: "{name} vuelve antes: a las {time}",
            unusable: "Ahora no se puede usar ninguna conexión de {agent}",
            ask: "{name} no se usa automáticamente",
            removed: "Se quitó «{name}»",
            turned_off: "«{name}» está desactivada",
            not_here: "Esta carpeta no usa «{name}»",
            gone: "Ahora no se puede usar «{name}»",
        },
        Lang::De => NoSourceWords {
            none: "{agent} hat noch keine Verbindung",
            all_off: "Alle Verbindungen von {agent} sind ausgeschaltet",
            not_in_folder: "Dieser Ordner hat keine nutzbare Verbindung für {agent}",
            signed_out: "Bei {agent} musst du dich neu anmelden",
            all_out: "Alle Verbindungen von {agent} sind aufgebraucht",
            back_at: "{name} ist zuerst wieder da: um {time}",
            unusable: "Gerade ist keine Verbindung von {agent} nutzbar",
            ask: "{name} wird nicht automatisch verwendet",
            removed: "„{name}“ wurde entfernt",
            turned_off: "„{name}“ ist ausgeschaltet",
            not_here: "Dieser Ordner verwendet „{name}“ nicht",
            gone: "„{name}“ ist gerade nicht nutzbar",
        },
        Lang::Fr => NoSourceWords {
            none: "{agent} n’a pas encore de connexion",
            all_off: "Toutes les connexions de {agent} sont désactivées",
            not_in_folder: "Ce dossier n’a aucune connexion {agent} utilisable",
            signed_out: "{agent} demande une nouvelle connexion au compte",
            all_out: "Toutes les connexions de {agent} sont épuisées",
            back_at: "{name} revient en premier, à {time}",
            unusable: "Aucune connexion de {agent} n’est utilisable pour le moment",
            ask: "{name} n’est pas utilisée automatiquement",
            removed: "« {name} » a été retirée",
            turned_off: "« {name} » est désactivée",
            not_here: "Ce dossier n’utilise pas « {name} »",
            gone: "« {name} » est inutilisable pour le moment",
        },
        Lang::Pt => NoSourceWords {
            none: "{agent} ainda não tem conexão",
            all_off: "Todas as conexões do {agent} estão desativadas",
            not_in_folder: "Esta pasta não tem conexão do {agent} que possa ser usada",
            signed_out: "{agent} precisa que você entre novamente",
            all_out: "Todas as conexões do {agent} estão esgotadas",
            back_at: "{name} volta primeiro, às {time}",
            unusable: "Nenhuma conexão do {agent} pode ser usada agora",
            ask: "{name} não é usada automaticamente",
            removed: "“{name}” foi removida",
            turned_off: "“{name}” está desativada",
            not_here: "Esta pasta não usa “{name}”",
            gone: "Não dá para usar “{name}” agora",
        },
        Lang::Ar => NoSourceWords {
            none: "لا يوجد اتصال لـ {agent} بعد",
            all_off: "كل اتصالات {agent} متوقفة",
            not_in_folder: "لا يوجد في هذا المجلد اتصال {agent} صالح للاستخدام",
            signed_out: "يحتاج {agent} إلى تسجيل الدخول من جديد",
            all_out: "نفدت كل اتصالات {agent}",
            back_at: "يعود {name} أولًا، في {time}",
            unusable: "لا يوجد اتصال {agent} صالح للاستخدام الآن",
            ask: "لا يُستخدم {name} تلقائيًا",
            removed: "أُزيل «{name}»",
            turned_off: "«{name}» متوقف",
            not_here: "لا يستخدم هذا المجلد «{name}»",
            gone: "يتعذّر استخدام «{name}» الآن",
        },
        Lang::Ru => NoSourceWords {
            none: "У {agent} пока нет подключения",
            all_off: "Все подключения {agent} отключены",
            not_in_folder: "В этой папке нет доступного подключения {agent}",
            signed_out: "Для {agent} нужно войти снова",
            all_out: "У {agent} исчерпаны все доступные квоты",
            back_at: "первым восстановится {name}: {time}",
            unusable: "Сейчас нет доступных подключений {agent}",
            ask: "{name} не используется автоматически",
            removed: "Подключение «{name}» удалено",
            turned_off: "Подключение «{name}» отключено",
            not_here: "Эта папка не использует «{name}»",
            gone: "Подключение «{name}» сейчас недоступно",
        },
        Lang::En => NoSourceWords {
            none: "{agent} has no connection yet",
            all_off: "All connections of {agent} are turned off",
            not_in_folder: "This folder has no {agent} connection that can be used",
            signed_out: "{agent} needs you to sign in again",
            all_out: "Everything {agent} could run on is used up",
            back_at: "{name} is back first, at {time}",
            unusable: "No connection of {agent} can be used right now",
            ask: "{name} isn’t used automatically",
            removed: "“{name}” was removed",
            turned_off: "“{name}” is turned off",
            not_here: "This folder doesn’t use “{name}”",
            gone: "“{name}” can’t be used right now",
        },
    }
}

/// Why no session of `agent` starts. `name` is the connection `outcome` is
/// about, and `at` when that one is back.
pub fn no_source(
    lang: Lang,
    outcome: &PickOutcome,
    agent: &str,
    name: &str,
    at: Option<&str>,
) -> String {
    let words = no_source_words(lang);
    let say = |template: &str| {
        template
            .replace("{agent}", agent)
            .replace("{name}", name)
            .replace("{time}", at.unwrap_or_default())
    };
    let why = match outcome {
        PickOutcome::NoSource { why } => why,
        PickOutcome::AskUser { .. } => return say(words.ask),
        _ => return say(words.unusable),
    };
    match why {
        NoSource::NotSetUp => say(words.none),
        NoSource::AllOff => say(words.all_off),
        NoSource::NotInThisFolder => say(words.not_in_folder),
        NoSource::SignInNeeded => say(words.signed_out),
        NoSource::AllOut {
            instance: Some(_), ..
        } if at.is_some() => {
            format!("{} · {}", say(words.all_out), say(words.back_at))
        }
        NoSource::AllOut { .. } => say(words.all_out),
        NoSource::Fixed { because, .. } => say(match because {
            OutReason::Removed => words.removed,
            OutReason::TurnedOff => words.turned_off,
            OutReason::NotInThisFolder => words.not_here,
            _ => words.gone,
        }),
        _ => say(words.unusable),
    }
}
