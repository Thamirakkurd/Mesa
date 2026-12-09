import org.jetbrains.kotlin.gradle.dsl.JvmTarget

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
        versionCode = System.getenv("MESA_VERSION_CODE")?.toIntOrNull() ?: 4
        versionName = System.getenv("MESA_VERSION_NAME") ?: "0.4.0-dev"
        ndk {
            abiFilters += "arm64-v8a"
        }
    }

    flavorDimensions += "channel"
    productFlavors {
        // Stable install: com.thamir.mesa
        create("prod") {
            dimension = "channel"
            resValue("string", "app_name", "Mesa")
            buildConfigField("Boolean", "IS_DEV_FLAVOR", "false")
        }
        // Side-by-side debug install: com.thamir.mesa.dev. The stable build can
        // inspect, launch and control it through Shizuku without Android
        // killing Mesa mid-session.
        create("dev") {
            dimension = "channel"
            applicationIdSuffix = ".dev"
            versionNameSuffix = "-dev"
            resValue("string", "app_name", "Mesa Dev")
            buildConfigField("Boolean", "IS_DEV_FLAVOR", "true")
        }
    }

    signingConfigs {
        val keystorePath = System.getenv("MESA_KEYSTORE_FILE")
        val keystore = keystorePath?.let(::file)
        if (keystorePath != null && keystore?.exists() == true) {
            create("release") {
                storeFile = keystore
                storePassword = System.getenv("MESA_KEYSTORE_PASS")
                keyAlias = System.getenv("MESA_KEY_ALIAS")
                keyPassword = System.getenv("MESA_KEY_PASS")
                storeType = "PKCS12"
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
