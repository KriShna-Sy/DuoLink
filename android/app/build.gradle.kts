plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "io.github.krishnasy.duolink"
    compileSdk = 35

    defaultConfig {
        applicationId = "io.github.krishnasy.duolink"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            // Signed with the debug key so CI artifacts install for testing.
            // F-Droid signs its own builds.
            signingConfig = signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
    dependenciesInfo {
        // No Google-signed dependency metadata blob (F-Droid requirement).
        includeInApk = false
        includeInBundle = false
    }
    lint {
        abortOnError = true
        warningsAsErrors = false
        disable += setOf("TrustAllX509TrustManager", "CustomX509TrustManager")
    }
}

// No AndroidX, no Play Services: only the Kotlin standard library, plus
// ZXing's core QR decoder (Apache-2.0, pure Java; R8 keeps only what is used).
dependencies {
    implementation("com.google.zxing:core:3.5.3")
}
