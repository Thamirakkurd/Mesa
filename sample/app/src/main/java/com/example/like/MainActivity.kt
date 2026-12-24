package com.example.like

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.material3.Text

class MainActivity : ComponentActivity() {
    external fun version(): String
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val ready = runCatching { System.loadLibrary("like_core") }.isSuccess
        setContent { Text("The test app runs. " + packageName + " " + ready) }
    }
}
