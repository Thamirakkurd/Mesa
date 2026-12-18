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

    // One production channel: com.thamir.mesa, arm64-v8a only. The flavor is
    // kept so the single release task stays `:app:assembleProdRelease`; the
    // former side-by-side `.dev` flavor is gone (a legacy install of it is
    // still recognised by the in-app updater, which never installs this
    // package over it).
    flavorDimensions += "channel"
    productFlavors {
        create("prod") {
            dimension = "channel"
            resValue("string", "app_name", "Mesa")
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
            val releaseSigning = signingConfigs.findByName("release")
            // Fail closed: a build that must be release-signed (MESA_REQUIRE_SIGNING)
            // never falls back to another key. Debug signing is an explicit CI
            // opt-in for unsigned verification builds only (MESA_ALLOW_DEBUG_SIGNING).
            if (releaseSigning == null && System.getenv("MESA_REQUIRE_SIGNING") == "true") {
                throw GradleException("MESA_REQUIRE_SIGNING is set but no release keystore is available")
            }
            signingConfig = when {
                releaseSigning != null -> releaseSigning
                System.getenv("MESA_ALLOW_DEBUG_SIGNING") == "true" ->
                    signingConfigs.getByName("debug")
                else -> null
            }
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

    testOptions {
        unitTests {
            // Robolectric reads the merged manifest and resources, so the tests
            // exercise the production activity and the manifest that ships.
            isIncludeAndroidResources = true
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

    testImplementation("junit:junit:4.13.2")
    testImplementation("androidx.test:core:1.6.1")
    testImplementation("androidx.test.ext:junit:1.2.1")
    testImplementation("org.robolectric:robolectric:4.14.1")
}
