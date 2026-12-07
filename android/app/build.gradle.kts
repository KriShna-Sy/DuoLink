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

    buildFeatures {
        buildConfig = true
    }

    // "full" has everything. "lite" leaves out notification mirroring and
    // SMS/call-log access: Google Play Protect blocks sideloaded apps that
    // ask for those in some countries (India, Singapore and others).
    flavorDimensions += "features"
    productFlavors {
        create("full") {
            dimension = "features"
            buildConfigField("boolean", "LITE", "false")
        }
        create("lite") {
            dimension = "features"
            versionNameSuffix = "-lite"
            buildConfigField("boolean", "LITE", "true")
        }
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
