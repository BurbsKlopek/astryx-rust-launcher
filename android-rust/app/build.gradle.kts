plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.astryxtv.rustlauncher"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.astryxtv.rustlauncher"
        minSdk = 26
        targetSdk = 35
        versionCode = 4
        versionName = "1.3.0"
    }

    splits {
        abi {
            isEnable = true
            reset()
            include("armeabi-v7a", "arm64-v8a")
            isUniversalApk = true
        }
    }

    signingConfigs {
        create("release") {
            val ksPath = (project.findProperty("ASTRYX_KEYSTORE_PATH") as? String)
                ?: System.getenv("ASTRYX_KEYSTORE_PATH")
            if (!ksPath.isNullOrBlank()) {
                storeFile = file(ksPath)
                storePassword = (project.findProperty("ASTRYX_KEYSTORE_PASSWORD") as? String)
                    ?: System.getenv("ASTRYX_KEYSTORE_PASSWORD")
                keyAlias = (project.findProperty("ASTRYX_KEY_ALIAS") as? String)
                    ?: System.getenv("ASTRYX_KEY_ALIAS")
                keyPassword = (project.findProperty("ASTRYX_KEY_PASSWORD") as? String)
                    ?: System.getenv("ASTRYX_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
            val relSigning = signingConfigs.getByName("release")
            if (relSigning.storeFile != null) {
                signingConfig = relSigning
            }
        }
        debug {
            isDebuggable = true
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }
}

dependencies {
    // Pure Native Rust build: zero WebView, zero AppCompat overhead
}
