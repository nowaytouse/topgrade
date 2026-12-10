class JpegXl < Formula
  desc "JPEG XL reference implementation - upstream HEAD"
  homepage "https://jpeg.org/jpegxl/index.html"
  license "BSD-3-Clause"

  head "https://github.com/libjxl/libjxl.git", branch: "main"

  depends_on "asciidoc" => :build
  depends_on "cmake" => :build
  depends_on "docbook-xsl" => :build
  depends_on "openjdk" => :build
  depends_on "pkgconf" => [:build, :test]
  depends_on "sphinx-doc" => :build

  depends_on "brotli"
  depends_on "gdk-pixbuf"
  depends_on "gettext"
  depends_on "giflib"
  depends_on "glib"
  depends_on "highway"
  depends_on "imath"
  depends_on "jpeg-turbo"
  depends_on "libavif"
  depends_on "libpng"
  depends_on "little-cms2"
  depends_on "openexr"
  depends_on "webp"

  uses_from_macos "libxml2" => :build
  uses_from_macos "libxslt" => :build

  def install
    jxl_jdk = Formula["openjdk"].opt_libexec
    jxl_jdk /= "openjdk.jdk/Contents/Home" if OS.mac?
    ENV["JAVA_HOME"] = jxl_jdk.to_s
    jni_platform = OS.mac? ? "darwin" : "linux"
    ENV.append_to_cflags "-I#{jxl_jdk}/include -I#{jxl_jdk}/include/#{jni_platform}"

    ENV.append_path "XML_CATALOG_FILES", etc/"xml/catalog"

    args = %W[
      -DBUILD_SHARED_LIBS=ON
      -DCMAKE_BUILD_TYPE=Release

      -DJPEGXL_ENABLE_BENCHMARK=ON
      -DJPEGXL_ENABLE_BOXES=ON
      -DJPEGXL_ENABLE_DOXYGEN=ON
      -DJPEGXL_ENABLE_EXAMPLES=ON
      -DJPEGXL_ENABLE_HWY_NEON=ON
      -DJPEGXL_ENABLE_JNI=ON
      -DJPEGXL_ENABLE_PLUGINS=ON
      -DJPEGXL_ENABLE_MANPAGES=ON
      -DJPEGXL_ENABLE_OPENEXR=ON
      -DJPEGXL_ENABLE_SJPEG=ON
      -DJPEGXL_ENABLE_SKCMS=ON
      -DJPEGXL_ENABLE_TOOLS=ON
      -DJPEGXL_ENABLE_TRANSCODE_JPEG=ON
      -DJPEGXL_ENABLE_VIEWERS=OFF

      -DJPEGXL_FORCE_SYSTEM_BROTLI=ON
      -DJPEGXL_FORCE_SYSTEM_GTEST=OFF
      -DJPEGXL_FORCE_SYSTEM_HWY=ON
      -DJPEGXL_FORCE_SYSTEM_LCMS2=ON

      -DJPEGXL_STATIC=OFF
      -DCMAKE_INSTALL_RPATH=#{rpath}
    ]

    system "cmake", "-S", ".", "-B", "build", *args, *std_cmake_args
    system "cmake", "--build", "build", "--parallel", ENV.make_jobs
    system "cmake", "--install", "build"

    # Fix nested JPEG XL gdk-pixbuf loader RPATH on macOS.
    if OS.mac?
      loaders = Dir[(lib/"gdk-pixbuf-2.0/*/loaders/libpixbufloader-jxl.so").to_s]
      odie "Expected exactly one JPEG XL loader" unless loaders.size == 1

      loader = loaders.first
      rpaths = Utils.safe_popen_read("otool", "-l", loader.to_s).scan(/path (.*?) \(offset \d+\)/).flatten

      if rpaths.include?("@loader_path/../lib")
        system "install_name_tool", "-rpath",
               "@loader_path/../lib", "@loader_path/../../..", loader
        system "codesign", "--force", "--sign", "-", loader
      elsif !rpaths.include?("@loader_path/../../..")
        odie "Unexpected JPEG XL loader RPATH: #{rpaths.inspect}"
      end

      system "codesign", "--verify", "--strict", loader
    end

    inreplace (lib/"pkgconfig").glob("*.pc"), prefix, opt_prefix
  end

  test do
    if OS.mac?
      loaders = Dir[(lib/"gdk-pixbuf-2.0/*/loaders/libpixbufloader-jxl.so").to_s]
      assert_equal 1, loaders.size
      output = Utils.safe_popen_read("gdk-pixbuf-query-loaders", loaders.first.to_s)
      assert_match(/"jxl" 5 "gdk-pixbuf"/, output)
    end
    system bin/"cjxl", test_fixtures("test.jpg"), "test.jxl"
    assert_path_exists testpath/"test.jxl"

    (testpath/"jxl_test.c").write <<~C
      #include <jxl/encode.h>
      #include <stdlib.h>

      int main(void) {
        JxlEncoder *enc = JxlEncoderCreate(NULL);
        if (enc == NULL) return EXIT_FAILURE;
        JxlEncoderDestroy(enc);
        return EXIT_SUCCESS;
      }
    C

    flags = Utils.safe_popen_read("pkgconf", "--cflags", "--libs", "libjxl").chomp.split
    system ENV.cc, "jxl_test.c", *flags, "-o", "jxl_test"
    system "./jxl_test"
  end
end
