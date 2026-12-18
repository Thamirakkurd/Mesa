package com.thamir.mesa

import android.content.Context
import android.os.Bundle
import android.service.voice.VoiceInteractionService
import android.service.voice.VoiceInteractionSession
import android.service.voice.VoiceInteractionSessionService
import android.speech.RecognitionService
import android.speech.SpeechRecognizer

/**
 * The protected assistant entrance. Android binds these only when the person
 * chose Mesa as their assistant. Every entrance leads to the same compact
 * command surface and the same Rust controller, so the typed path, the floating
 * mic and the assistant button cannot differ in what they do.
 */
class MesaVoiceInteractionService : VoiceInteractionService()

/** Creates one session each time the assistant button or gesture is used. */
class MesaVoiceInteractionSessionService : VoiceInteractionSessionService() {
    override fun onNewSession(args: Bundle?): VoiceInteractionSession =
        MesaVoiceInteractionSession(this)
}

/** Shows the visible command surface and gets out of its way. */
class MesaVoiceInteractionSession(context: Context) : VoiceInteractionSession(context) {
    override fun onShow(args: Bundle?, showFlags: Int) {
        super.onShow(args, showFlags)
        startAssistantActivity(AssistantCommandActivity.intent(context, startMic = true))
        hide()
    }
}

/**
 * Required by the assistant metadata. Mesa transcribes with its own local
 * engine, so this reports that it cannot recognise and never listens.
 */
class MesaRecognitionService : RecognitionService() {
    override fun onStartListening(recognizerIntent: android.content.Intent?, listener: Callback?) {
        listener?.error(SpeechRecognizer.ERROR_CLIENT)
    }

    override fun onCancel(listener: Callback?) {}

    override fun onStopListening(listener: Callback?) {}
}
