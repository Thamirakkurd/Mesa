import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.thamir.mesa"
    compileSdk = 36
    ndkVersion = "28.2.13676358"

    defaultConfig {
        applicationId = "com.thamir.mesa"
        minSdk = 29
        targetSdk = 36
        versionCode = 2
        versionName = "0.2.0-spike2"
        ndk {
            abiFilters += "arm64-v8a"
        }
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
}
