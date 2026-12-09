import org.jetbrains.kotlin.gradle.dsl.JvmTarget

fun buildConfigString(value: String): String =
    "\"" + value.replace("\\", "\\\\").replace("\"", "\\\"") + "\""

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.thamir.mesa"
    compileSdk = 36
    ndkVersion = "28.2.13676358"

    buildFeatures {
        buildConfig = true
    }

    defaultConfig {
        applicationId = "com.thamir.mesa"
        minSdk = 29
        targetSdk = 36
        versionCode = 4
        versionName = "0.4.0-phase2"
        ndk {
            abiFilters += "arm64-v8a"
        }
        buildConfigField(
            "String",
            "GOOGLE_CLIENT_ID",
            buildConfigString(System.getenv("MESA_GOOGLE_CLIENT_ID") ?: ""),
        )
        buildConfigField(
            "String",
            "GOOGLE_CLIENT_SECRET",
            buildConfigString(System.getenv("MESA_GOOGLE_CLIENT_SECRET") ?: ""),
        )
        buildConfigField(
            "String",
            "GOOGLE_CLOUD_PROJECT",
            buildConfigString(System.getenv("MESA_GOOGLE_CLOUD_PROJECT") ?: ""),
        )
    }

    signingConfigs {
        val keystorePath = System.getenv("MESA_KEYSTORE_PATH")
        if (keystorePath != null) {
            create("release") {
                storeFile = file(keystorePath)
                storePassword = System.getenv("MESA_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("MESA_KEY_ALIAS")
                keyPassword = System.getenv("MESA_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.findByName("release")
        }
    }

    packaging {
        jniLibs {
            useLegacyPackaging = true
            // CI already stripped these; never let AGP strip or rewrite the
            // 16 KB-aligned static PRoot loader.
            keepDebugSymbols += setOf("**/libproot.so", "**/libproot_loader.so")
        }
    }

    lint {
        checkReleaseBuilds = false
        abortOnError = false
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlin {
        compilerOptions {
            jvmTarget.set(JvmTarget.JVM_17)
        }
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.16.0")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.browser:browser:1.8.0")
}
