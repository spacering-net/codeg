// Writes `android-codeg_prefs.preferences_pb` with the real DataStore 1.1.1
// serializer (the version codeg-android ships). From this directory:
//   J=<gradle cache>/androidx.datastore/datastore-preferences-core-jvm/1.1.1/<hash>/datastore-preferences-core-jvm-1.1.1.jar
//   javac -d /tmp/gen -cp "$J" GenAndroid.java && java -cp "$J:/tmp/gen" GenAndroid android-codeg_prefs.preferences_pb
import androidx.datastore.preferences.PreferencesProto.PreferenceMap;
import androidx.datastore.preferences.PreferencesProto.Value;
import java.io.FileOutputStream;

// Writes a PreferenceMap the way DataStore 1.1.1's PreferencesSerializer does
// (`PreferenceMap.writeTo`), with the keys codeg-android kept in codeg_prefs.
public class GenAndroid {
  public static void main(String[] args) throws Exception {
    String profiles = "[{\"id\":\"3f2c1a9e-5b7d-4e21-9c3a-1d2e3f4a5b6c\",\"name\":\"Work laptop\",\"baseUrl\":\"http://192.168.31.8:3080\"},"
        + "{\"id\":\"8a7b6c5d-4e3f-4a1b-8c2d-0e1f2a3b4c5d\",\"name\":\"家里的 Mac\",\"baseUrl\":\"https://codeg.example.org\"}]";
    PreferenceMap map = PreferenceMap.newBuilder()
        .putPreferences("theme_mode", Value.newBuilder().setString("dark").build())
        .putPreferences("chat_html_rendering", Value.newBuilder().setBoolean(true).build())
        .putPreferences("server_profiles", Value.newBuilder().setString(profiles).build())
        .putPreferences("selected_server_id", Value.newBuilder().setString("8a7b6c5d-4e3f-4a1b-8c2d-0e1f2a3b4c5d").build())
        .putPreferences("recent_searches", Value.newBuilder().setString("[\"fix\"]").build())
        .putPreferences("some_long", Value.newBuilder().setLong(1234567890123L).build())
        .putPreferences("some_double", Value.newBuilder().setDouble(2.5).build())
        .build();
    try (FileOutputStream out = new FileOutputStream(args[0])) { map.writeTo(out); }
  }
}
